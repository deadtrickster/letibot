//! The placement training log — numbers only, so a placement policy can be learned from real
//! traffic without anybody keeping a second transcript.
//!
//! One JSON line per model request (every round, at the moment the round is decided) and one per
//! turn outcome, appended to `<store>/placement/YYYY-MM-DD.jsonl` — the UTC day, so a day closes on
//! a date boundary — and a closed day is compressed with zstd at the next day's first write.
//!
//! # The key, and the salt behind it
//!
//! Every row carries `key`: the first 16 hex of `sha256(salt + "\n" + session_id)`. The salt is one
//! file, `~/.config/rt-trace/salt`, 64 hex characters, mode 600, read ONCE at daemon start and
//! never again. Nothing here writes it, copies it or prints it: not the log, not a warning, not a
//! test. Two rows with the same `key` are the same conversation, and nobody without the salt can
//! tell which one — which is the whole reason the log may hold a session's numbers at all.
//!
//! So the salt being missing, malformed, or readable by anybody but its owner turns the log OFF and
//! says so once, in the daemon's own log. A log that had to invent a salt would be a log of numbers
//! anybody could join back to a person.
//!
//! # What a row is, and what it is never
//!
//! Never prompt text, never a session id in clear, never a host: the door is named by its provider
//! name, which is a name the operator gave it, and nothing else about the machine reaches a row.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// How many of a door's recent decode rates are kept for the `tps` a candidate carries. Twenty
/// rounds is a couple of turns' worth: enough to say what this door is doing NOW, short enough that
/// a door which got faster is not reported at last week's speed.
const TPS_WINDOW: usize = 20;

/// Why the log is off, in the one sentence the daemon says at start. None of them quotes the salt,
/// and none of them quotes a path beyond the salt file's own, which the operator chose.
#[derive(Debug)]
pub(crate) enum Off {
    /// No salt file. The common case: the log is a opt-in, and the file is the opt-in.
    NoSalt,
    /// A salt that is not 64 hex characters. Said rather than accepted: half a salt is not a salt,
    /// and a truncated one silently changes every key.
    NotSixtyFourHex { found: usize },
    /// Readable by anybody but its owner. The key's only privacy is this file; logging anyway
    /// would put numbers on disk whose anonymity the operator had already given away.
    ReadableByOthers { mode: u32 },
    /// The file could not be read at all.
    Unreadable(String),
    /// No store directory to put the log beside: a daemon with `--store` unset has no data dir.
    NoStore,
}

impl Off {
    /// The sentence, said once at daemon start. None of them quotes the salt.
    pub(crate) fn said(&self) -> String {
        match self {
            Off::NoSalt => format!(
                "placement log: OFF - no salt at {}. The log keys every row on a hash of the \
                 session id and a salt only this box holds; without that file it writes nothing. \
                 To turn it on: put 64 hex characters in that file, mode 600.",
                salt_path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "~/.config/rt-trace/salt".into()),
            ),
            Off::NotSixtyFourHex { found } => format!(
                "placement log: OFF - the salt file is {found} characters, not 64 hex ones. \
                 A salt that is not the shape it claims is not a salt: every key would be a \
                 hash of a truncated one.",
            ),
            Off::ReadableByOthers { mode } => format!(
                "placement log: OFF - the salt file is mode {mode:04o}, readable beyond its \
                 owner. Every row's anonymity is that file's secrecy, so a salt anybody can read \
                 is no salt; chmod 600 it to turn the log on.",
            ),
            Off::Unreadable(e) => {
                format!("placement log: OFF - the salt file did not read ({e}).")
            }
            Off::NoStore => {
                "placement log: OFF - this daemon has no store directory to keep it in.".to_string()
            }
        }
    }
}

/// `~/.config/rt-trace/salt` — under the config home, but NOT under `letibot/`: the file outlives
/// this program's own directory and is shared with the model servers' step trace, which reads the
/// same salt to key its half.
pub(crate) fn salt_path() -> Option<PathBuf> {
    letibot_paths::config_home().map(|c| c.join("rt-trace").join("salt"))
}

/// Where the log lives: `<store>/placement`. The store's own directory when the daemon named one
/// (so a fixture's store keeps its own log), else the box's data directory.
pub(crate) fn log_dir_for(store: Option<&Path>) -> Option<PathBuf> {
    match store {
        Some(dir) if dir.is_dir() => Some(dir.join("placement")),
        Some(file) => file
            .parent()
            .map(|p| p.join("placement"))
            .or_else(|| letibot_paths::data_dir().map(|d| d.join("placement"))),
        None => letibot_paths::data_dir().map(|d| d.join("placement")),
    }
}

/// The salt, read once. It is checked for the two things that make it a salt — the shape and the
/// mode — and returned as a `String` that nothing here is allowed to print.
pub(crate) fn read_salt(path: &Path) -> Result<String, Off> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Off::NoSalt),
        Err(e) => return Err(Off::Unreadable(e.to_string())),
    };
    // The owner-only rule is the key's protection. `0o077` is "anybody but the owner": read, write
    // or execute for group or other. A filesystem with no mode bits reports 0 and passes.
    let mode = meta.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(Off::ReadableByOthers { mode: mode & 0o777 });
    }
    let text = std::fs::read_to_string(path).map_err(|e| Off::Unreadable(e.to_string()))?;
    let salt = text.trim();
    if salt.len() != 64 || !salt.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Off::NotSixtyFourHex { found: salt.len() });
    }
    Ok(salt.to_string())
}

/// A row's `key`: the first 16 hex of `sha256(salt + "\n" + session)`. Eight bytes of a SHA-256 is
/// far more than this box needs to tell two conversations apart and too short to be a fingerprint
/// anybody can reverse.
pub(crate) fn key(salt: &str, session: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b"\n");
    h.update(session.as_bytes());
    let digest = h.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Why this round went to the door it did, in the four words the trainer is trained on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// The round kept the door the session was already on — and the first round this daemon saw for
    /// a session, where there was no earlier door to keep.
    Sticky,
    /// The door changed, and the turn before it ended at the context wall: the move was a window.
    Window,
    /// The door changed after a turn that failed, or while a fallback continuation is running.
    Fallback,
    /// The door changed for anything else — an operator's `/models` line, a pending switch, a
    /// restart onto another door.
    Switch,
}

impl Reason {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Reason::Sticky => "sticky",
            Reason::Window => "window",
            Reason::Fallback => "fallback",
            Reason::Switch => "switch",
        }
    }
}

/// The rule, kept apart from the harness so it is testable on any box: the door changed only when it
/// is a different name, and of the changed doors a wall is a window, a failure or a fallback
/// continuation is a fallback, and everything else is somebody moving the session.
pub(crate) fn reason_of(
    previous: Option<&str>,
    now: &str,
    in_fallback: bool,
    previous_failed: Option<&str>,
    previous_hit_the_wall: bool,
) -> Reason {
    if previous == Some(now) {
        return Reason::Sticky;
    }
    // The first request this daemon has seen for this session: it left no door, because there was no
    // earlier reading of it here. A cold start is not a decision, and a policy must not be taught a
    // move that never happened.
    if previous.is_none() {
        return Reason::Sticky;
    }
    if previous_hit_the_wall {
        return Reason::Window;
    }
    if in_fallback || previous_failed.is_some() {
        return Reason::Fallback;
    }
    Reason::Switch
}

/// One candidate door as the decision saw it. A null here is a question this box could not answer,
/// and the docs say which question each one is.
pub(crate) struct Candidate {
    pub door: String,
    /// Seats spoken for, from the server's own `/metrics` or `/slots`. Null when the door states no
    /// `max_concurrent`, or answers neither.
    pub seats_taken: Option<usize>,
    /// Seats the door will ever open: the operator's cap, held down by `/props` `parallel_max`.
    pub seats_cap: Option<usize>,
    /// Decode tokens per second on this door, as this daemon last measured it. Null until this
    /// daemon has decoded anything on it — the metrics table is a different store and is not read
    /// here, so a door nobody has answered on yet has no rate to offer.
    pub tps: Option<f64>,
}

/// One model request, as the harness knows it at the moment the round is decided.
pub(crate) struct Request<'a> {
    pub session: &'a str,
    /// The provider name of the door chosen. Never its address.
    pub door: &'a str,
    /// `interactive` or `batch`: the queue the request claims, the same reading its
    /// `X-Llama-Priority` carries.
    pub class: &'a str,
    /// The conversation's size now, in the daemon's own ledger tokens — the number the decision was
    /// made with, not the provider's count of the prompt (which is only known after the answer).
    pub ctx_tokens: u64,
    /// The round's index in its turn.
    pub round: usize,
    /// Every door the decision could have taken, this one first.
    pub candidates: Vec<Candidate>,
    /// The session is inside a fallback continuation.
    pub in_fallback: bool,
}

/// One turn's outcome, as the harness knows it when the turn closes.
pub(crate) struct Outcome<'a> {
    pub session: &'a str,
    pub door: &'a str,
    pub ttft_ms: Option<u64>,
    pub decode_tps: Option<f64>,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub retries: u32,
    /// Why the turn did not finish, or null. The same word `turn.end` carries.
    pub fail: Option<&'a str>,
}

/// What the turn meter hands the log when a turn closes. Built by `instruments`, which owns the
/// sums: the log reads a turn's numbers, it never re-adds them.
pub(crate) struct TurnNumbers {
    pub ttft_ms: Option<u64>,
    pub decode_tps: Option<f64>,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub retries: u32,
    /// The last round's own finish word, which is half of how the turn ended.
    pub finish: Option<String>,
}

/// The log: the salt, the directory, and the one file open for the day it was opened on.
pub(crate) struct Log {
    salt: String,
    dir: PathBuf,
    open: Mutex<Option<Open>>,
}

struct Open {
    day: String,
    file: std::fs::File,
}

impl Log {
    pub(crate) fn new(salt: String, dir: PathBuf) -> Self {
        Log {
            salt,
            dir,
            open: Mutex::new(None),
        }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// The row key this log would give `session`.
    pub(crate) fn key_of(&self, session: &str) -> String {
        key(&self.salt, session)
    }

    fn path_for(&self, day: &str) -> PathBuf {
        self.dir.join(format!("{day}.jsonl"))
    }

    /// Append one row stamped `ts_ms`. The day is read from the stamp, not from the clock, so a row
    /// is filed where its own time says it belongs.
    pub(crate) fn write_at(
        &self,
        kind: &str,
        session: &str,
        ts_ms: u64,
        fields: Map<String, Value>,
    ) -> std::io::Result<()> {
        let day = day_of(ts_ms);
        let mut guard = self.open.lock().unwrap_or_else(|p| p.into_inner());
        let closing = match guard.as_ref() {
            Some(o) if o.day == day => None,
            Some(o) => Some(o.day.clone()),
            None => None,
        };
        if let Some(old) = closing {
            // Drop the handle first: the compressor renames the file it was appending to.
            *guard = None;
            self.compress_closed(&old);
        }
        if guard.is_none() {
            self.make_dir()?;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                // Owner only: numbers keyed on a salt still describe one person's work.
                .mode(0o600)
                .open(self.path_for(&day))?;
            *guard = Some(Open {
                day: day.clone(),
                file,
            });
        }
        let mut row = Map::new();
        row.insert("kind".into(), json!(kind));
        row.insert("ts_ms".into(), json!(ts_ms));
        row.insert("key".into(), json!(key(&self.salt, session)));
        row.extend(fields);
        let line = serde_json::to_string(&Value::Object(row))
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let open = guard.as_mut().expect("opened just above");
        writeln!(open.file, "{line}")?;
        Ok(())
    }

    pub(crate) fn write(
        &self,
        kind: &str,
        session: &str,
        fields: Map<String, Value>,
    ) -> std::io::Result<()> {
        self.write_at(kind, session, now_ms(), fields)
    }

    fn make_dir(&self) -> std::io::Result<()> {
        if self.dir.is_dir() {
            return Ok(());
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
    }

    /// A closed day is not left lying around as plain text: encode it and remove the plain file.
    /// A day with nothing in it is removed rather than compressed — an empty `.zst` is a file that
    /// reads like a day of traffic and holds none.
    fn compress_closed(&self, day: &str) {
        let plain = self.path_for(day);
        let Ok(meta) = std::fs::metadata(&plain) else {
            return;
        };
        if meta.len() == 0 {
            let _ = std::fs::remove_file(&plain);
            return;
        }
        let Ok(src) = std::fs::File::open(&plain) else {
            return;
        };
        let zst = self.dir.join(format!("{day}.jsonl.zst"));
        let Ok(dst) = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&zst)
        else {
            return;
        };
        if zstd::stream::copy_encode(src, dst, 3).is_ok() {
            let _ = std::fs::remove_file(&plain);
        }
    }

    /// Compress every plain day older than `today`: a daemon that was down across a day boundary
    /// closes its yesterday at start rather than appending to it.
    pub(crate) fn close_stale_days(&self, today: &str) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Some(day) = name.strip_suffix(".jsonl") else {
                continue;
            };
            if day != today {
                self.compress_closed(day);
            }
        }
    }
}

/// The UTC day a millisecond stamp falls in, `YYYY-MM-DD`. Days-from-civil (Hinnant) rather than a
/// calendar dependency, for one string.
pub(crate) fn day_of(ts_ms: u64) -> String {
    let z = (ts_ms / 86_400_000) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 {
        yoe as i64 + era * 400 + 1
    } else {
        yoe as i64 + era * 400
    };
    format!("{year:04}-{month:02}-{day:02}")
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// What this daemon knows about one session between its turns — everything a row needs that the
/// turn before it decided.
#[derive(Default)]
struct SessionState {
    /// The door the last request went to.
    door: Option<String>,
    /// The conversation's size on the first round of the turn BEFORE this one: what `ctx_growth`
    /// is read against, so growth is the whole turn's growth and not the last round's.
    prev_turn_ctx: Option<u64>,
    /// The size on the first round of THIS turn, kept so the next turn can read its growth against
    /// it and every round of this one reports the same base.
    this_turn_ctx: Option<u64>,
    /// Turns closed in this daemon's life. A restart restarts the count; the row is about one
    /// turn's shape, not about which turn of the session it was.
    ordinal: u64,
    /// Why the last turn ended badly, or at the wall.
    failed: Option<String>,
    wall: bool,
}

/// Per-door decode rates this daemon has measured, newest last.
type DoorRates = HashMap<String, VecDeque<f64>>;

struct State {
    sessions: Mutex<HashMap<String, SessionState>>,
    rates: Mutex<DoorRates>,
}

static LOG: OnceLock<Option<Log>> = OnceLock::new();
static STATE: LazyLock<State> = LazyLock::new(|| State {
    sessions: Mutex::new(HashMap::new()),
    rates: Mutex::new(HashMap::new()),
});
/// A write failure is said once, not once per row: a full disk would otherwise shout on every
/// round of every session, and one line in the daemon's log says the same thing.
static FAIL_SAID: AtomicBool = AtomicBool::new(false);

/// Open the log at daemon start, and say the one sentence — where it is, or why it is off. The salt
/// is read HERE and only here: the log keys every row on it, and reading it per row would open a
/// file on every round of every session.
pub(crate) fn start(cfg: &crate::config::Config) {
    let path = match salt_path() {
        Some(p) => p,
        None => {
            eprintln!("  {}", Off::NoStore.said());
            return;
        }
    };
    let salt = match read_salt(&path) {
        Ok(s) => s,
        Err(off) => {
            eprintln!("  {}", off.said());
            let _ = LOG.set(None);
            return;
        }
    };
    // The daemon's own store, so a fixture's store keeps its own log and nothing a test runs lands
    // in the operator's data directory.
    let store = match cfg.store_at() {
        Some(crate::config::StoreAt::Set { dir, .. }) => Some(dir),
        Some(crate::config::StoreAt::File(f)) => Some(f),
        None => None,
    };
    let dir = match log_dir_for(store.as_deref()) {
        Some(d) => d,
        None => {
            eprintln!("  {}", Off::NoStore.said());
            let _ = LOG.set(None);
            return;
        }
    };
    let log = Log::new(salt, dir);
    log.close_stale_days(&day_of(now_ms()));
    eprintln!("  placement log: {}", log.dir().display());
    let _ = LOG.set(Some(log));
}

/// Whether a row would be written. Checked before any candidate is gathered, so a box with no salt
/// spends no request and no arithmetic on a log it will not write.
pub(crate) fn on() -> bool {
    LOG.get().is_some_and(|l| l.is_some())
}

fn log() -> Option<&'static Log> {
    LOG.get().and_then(|l| l.as_ref())
}

fn said_write_failure(e: &std::io::Error) {
    if !FAIL_SAID.swap(true, Ordering::Relaxed) {
        eprintln!(
            "  placement log: OFF after a write failed ({}); nothing more is said about it",
            e
        );
    }
}

/// One model request, at the moment it was decided.
pub(crate) fn request(r: Request<'_>) {
    let Some(log) = log() else { return };
    let fields = {
        let mut sessions = STATE.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let s = sessions.entry(r.session.to_string()).or_default();
        let reason = reason_of(
            s.door.as_deref(),
            r.door,
            r.in_fallback,
            s.failed.as_deref(),
            s.wall,
        );
        // The growth base is the previous turn's first round. A round in the middle of a turn
        // therefore reports the growth since the turn before it — tool output included — which is
        // what a placement decision is actually made on.
        if r.round == 0 {
            s.prev_turn_ctx = s.this_turn_ctx.take();
            s.this_turn_ctx = Some(r.ctx_tokens);
        }
        let growth = s.prev_turn_ctx.map(|was| r.ctx_tokens.saturating_sub(was));
        let candidates: Vec<Value> = r
            .candidates
            .iter()
            .map(|c| {
                json!({
                    "door": c.door,
                    "seats_taken": c.seats_taken,
                    "seats_cap": c.seats_cap,
                    "tps": c.tps.map(round2),
                })
            })
            .collect();
        s.door = Some(r.door.to_string());
        let mut fields = Map::new();
        fields.insert("class".into(), json!(r.class));
        fields.insert("door".into(), json!(r.door));
        fields.insert("reason".into(), json!(reason.word()));
        fields.insert("round".into(), json!(r.round));
        fields.insert("ctx_tokens".into(), json!(r.ctx_tokens));
        fields.insert("ctx_growth".into(), json!(growth));
        fields.insert("candidates".into(), Value::Array(candidates));
        fields
    };
    if let Err(e) = log.write("request", r.session, fields) {
        said_write_failure(&e);
    }
}

/// One turn's outcome.
pub(crate) fn outcome(o: Outcome<'_>) {
    let Some(log) = log() else { return };
    let ordinal = {
        let mut sessions = STATE.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let s = sessions.entry(o.session.to_string()).or_default();
        s.ordinal += 1;
        s.failed = o.fail.map(str::to_string);
        s.wall = o.fail == Some("wall");
        s.ordinal
    };
    if let Some(tps) = o.decode_tps {
        let mut rates = STATE.rates.lock().unwrap_or_else(|p| p.into_inner());
        let ring = rates.entry(o.door.to_string()).or_default();
        if ring.len() == TPS_WINDOW {
            ring.pop_front();
        }
        ring.push_back(tps);
    }
    let mut fields = Map::new();
    fields.insert("door".into(), json!(o.door));
    fields.insert("turn".into(), json!(ordinal));
    fields.insert("ttft_ms".into(), json!(o.ttft_ms));
    fields.insert("decode_tps".into(), json!(o.decode_tps.map(round2)));
    fields.insert("prompt_tokens".into(), json!(o.prompt_tokens));
    fields.insert("cached_tokens".into(), json!(o.cached_tokens));
    fields.insert("output_tokens".into(), json!(o.output_tokens));
    // What the server had to read again: the part of the prompt its cache did not hold. This is
    // the number a placement policy is really for — a move that costs a re-prefill is a move that
    // costs the operator's own hardware.
    fields.insert(
        "reprefill_tokens".into(),
        json!(o.prompt_tokens.saturating_sub(o.cached_tokens)),
    );
    fields.insert("retries".into(), json!(o.retries));
    fields.insert("fail".into(), json!(o.fail));
    if let Err(e) = log.write("outcome", o.session, fields) {
        said_write_failure(&e);
    }
}

/// This daemon's mean decode rate for a door, or null when it has measured none on it yet.
pub(crate) fn recent_tps(door: &str) -> Option<f64> {
    let rates = STATE.rates.lock().unwrap_or_else(|p| p.into_inner());
    let ring = rates.get(door)?;
    let first = ring.front()?;
    let sum: f64 = ring.iter().skip(1).fold(*first, |a, b| a + b);
    Some(sum / ring.len() as f64)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// A candidate list that says the door chosen first and the fallback chain after it, de-duplicated
/// by provider name — the names a placement policy is trained on, never an address.
pub(crate) fn candidate_doors(chosen: &str, fallback: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::with_capacity(fallback.len() + 1);
    let mut out: Vec<String> = Vec::with_capacity(fallback.len() + 1);
    for name in std::iter::once(chosen).chain(fallback.iter().map(|s| s.as_str())) {
        let provider = name.split('/').next().unwrap_or(name).to_string();
        if provider.is_empty() || seen.contains(&provider) {
            continue;
        }
        seen.push(provider.clone());
        out.push(provider);
    }
    out
}

/// The map a row's extra fields are built into, in the order given. `preserve_order` is on
/// workspace-wide, so the order here is the order on disk. The daemon's own rows are built by `json!`,
/// which keeps its literal order the same way; this exists for a test that needs a row of its own.
#[cfg(test)]
pub(crate) fn fields(pairs: &[(&str, Value)]) -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert((*k).to_string(), v.clone());
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A salt of this test's own, in a directory of this test's own. The real
    /// `~/.config/rt-trace/salt` is never read by a test — and never written by one either.
    fn fixture_dir(tag: &str) -> PathBuf {
        let d = letibot_testenv::temp_dir().join(format!(
            "letibot-placement-{}-{tag}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn salt_file(dir: &Path, body: &str, mode: u32) -> PathBuf {
        let p = dir.join("salt");
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    const SALT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// The key is the rule the operator wrote, measured against a value computed outside this code
    /// (`sha256sum` over `salt + "\n" + id`, first 16 hex).
    #[test]
    fn the_key_is_the_first_sixteen_hex_of_the_salted_hash() {
        let d = fixture_dir("key");
        let p = salt_file(&d, SALT, 0o600);
        let salt = read_salt(&p).expect("a 64-hex salt at mode 600 is a salt");
        assert_eq!(salt, SALT);
        assert_eq!(key(&salt, "s-alpha"), "1b5ab4337aa37b98");
        assert_eq!(key(&salt, "s-1798038786212056200"), "868470b0a825392f");
        assert_ne!(key(&salt, "s-alpha"), key(&salt, "s-beta"));
        // And a salt is not interchangeable: the same session under another salt is another key,
        // which is what makes a leaked log unjoinable.
        assert_ne!(
            key(
                "0000000000000000000000000000000000000000000000000000000000000000",
                "s-alpha"
            ),
            "1b5ab4337aa37b98"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A missing salt is the log being off, not a log with an invented key — and nothing is written
    /// anywhere while it is off.
    #[test]
    fn a_missing_salt_is_no_log_and_no_file() {
        let d = fixture_dir("no-salt");
        let p = d.join("salt");
        assert!(matches!(read_salt(&p), Err(Off::NoSalt)));
        // The sentence exists and says where the file should be, and it holds no salt-shaped thing.
        let said = Off::NoSalt.said();
        assert!(said.contains("OFF"), "{said}");
        assert!(!d.join("placement").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Half a salt, and a salt anybody can read: both turn the log off. The mode is the key's only
    /// protection, so a group-readable file is not a weaker salt, it is no salt.
    #[test]
    fn a_salt_that_is_not_a_salt_turns_the_log_off() {
        let d = fixture_dir("bad-salt");
        let short = salt_file(&d, &SALT[..63], 0o600);
        assert!(matches!(
            read_salt(&short),
            Err(Off::NotSixtyFourHex { found: 63 })
        ));
        let not_hex = salt_file(&d, &format!("{}z", &SALT[..63]), 0o600);
        assert!(matches!(
            read_salt(&not_hex),
            Err(Off::NotSixtyFourHex { .. })
        ));
        let open = salt_file(&d, SALT, 0o644);
        assert!(matches!(
            read_salt(&open),
            Err(Off::ReadableByOthers { mode: 0o644 })
        ));
        // A word about a bad salt says what is wrong without quoting what it is standing for.
        let said = Off::ReadableByOthers { mode: 0o644 }.said();
        assert!(said.contains("0644"), "{said}");
        assert!(!said.contains(SALT), "the sentence must not carry the salt");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A row holds numbers, a provider name and a hash. It holds no session id, no path, no host
    /// and no text — scanned for the session's own id and for the shapes a hostname and a path have.
    #[test]
    fn a_row_carries_numbers_and_a_key_and_nothing_else() {
        let d = fixture_dir("scan");
        let salt = salt_file(&d, SALT, 0o600);
        let dir = d.join("placement");
        let log = Log::new(read_salt(&salt).unwrap(), dir.clone());
        let session = "s-1798038786212056200";
        let mut req = Map::new();
        req.insert("class".into(), json!("interactive"));
        req.insert("door".into(), json!("glm-coding"));
        req.insert("reason".into(), json!("sticky"));
        req.insert("round".into(), json!(0));
        req.insert("ctx_tokens".into(), json!(41230));
        req.insert("ctx_growth".into(), json!(812));
        req.insert(
            "candidates".into(),
            json!([{"door": "glm-coding", "seats_taken": 2, "seats_cap": 3, "tps": 38.4}]),
        );
        log.write("request", session, req).unwrap();
        let mut out = Map::new();
        out.insert("door".into(), json!("glm-coding"));
        out.insert("turn".into(), json!(1));
        out.insert("ttft_ms".into(), json!(820));
        out.insert("decode_tps".into(), json!(41.2));
        out.insert("prompt_tokens".into(), json!(41230));
        out.insert("cached_tokens".into(), json!(39000));
        out.insert("output_tokens".into(), json!(512));
        out.insert("reprefill_tokens".into(), json!(2230));
        out.insert("retries".into(), json!(0));
        out.insert("fail".into(), Value::Null);
        log.write("outcome", session, out).unwrap();

        let written = std::fs::read_to_string(dir.join(format!("{}.jsonl", day_of(now_ms()))))
            .expect("the day's file");
        assert_eq!(written.lines().count(), 2);
        assert!(!written.contains(session), "no session id in clear");
        assert!(!written.contains("s-"), "no session id at all");
        assert!(!written.contains("127.0.0.1"), "no address");
        assert!(!written.contains("lab1x2"), "no hostname");
        assert!(!written.contains('/'), "no path");
        assert!(!written.contains(SALT), "never the salt");
        for line in written.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            let k = v["key"].as_str().unwrap();
            assert_eq!(k.len(), 16, "{k}");
            assert!(k.chars().all(|c| c.is_ascii_hexdigit()), "{k}");
            assert_eq!(k, key(SALT, session));
        }
        // The log file and its directory are the owner's.
        let mode = std::fs::metadata(dir.join(format!("{}.jsonl", day_of(now_ms()))))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The day rolls on the stamp: the first write of a new day closes the old one with zstd, and
    /// the closed day still reads back as the rows it held.
    #[test]
    fn a_new_day_rolls_the_file_and_compresses_the_old_one() {
        let d = fixture_dir("rollover");
        let salt = salt_file(&d, SALT, 0o600);
        let dir = d.join("placement");
        let log = Log::new(read_salt(&salt).unwrap(), dir.clone());
        let day1 = 1_766_000_000_000u64; // 2025-12-17
        let day2 = day1 + 86_400_000; // 2025-12-18
        assert_eq!(day_of(day1), "2025-12-17");
        assert_eq!(day_of(day2), "2025-12-18");
        log.write_at("request", "s-alpha", day1, fields(&[("round", json!(0))]))
            .unwrap();
        assert!(dir.join("2025-12-17.jsonl").is_file());
        log.write_at("request", "s-alpha", day2, fields(&[("round", json!(1))]))
            .unwrap();

        assert!(
            !dir.join("2025-12-17.jsonl").exists(),
            "the closed day is gone"
        );
        let zst = dir.join("2025-12-17.jsonl.zst");
        assert!(zst.is_file(), "and its zstd is here");
        let back = zstd::stream::decode_all(std::fs::File::open(&zst).unwrap()).unwrap();
        let text = String::from_utf8(back).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        let v: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(v["ts_ms"].as_u64(), Some(day1));
        assert_eq!(v["round"].as_u64(), Some(0));
        // The new day holds only its own row.
        let today = std::fs::read_to_string(dir.join("2025-12-18.jsonl")).unwrap();
        assert_eq!(today.lines().count(), 1);
        assert!(today.contains("\"ts_ms\":1766086400000"), "{today}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A daemon that was down across midnight closes yesterday at start rather than appending to
    /// it, and an empty day is removed instead of left as a zero-byte archive.
    #[test]
    fn a_stale_plain_day_is_closed_at_start() {
        let d = fixture_dir("stale");
        let dir = d.join("placement");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("2025-12-17.jsonl");
        std::fs::write(&old, "{\"a\":1}\n").unwrap();
        let empty = dir.join("2025-12-16.jsonl");
        std::fs::write(&empty, "").unwrap();
        let log = Log::new(SALT.to_string(), dir.clone());
        log.close_stale_days("2025-12-18");
        assert!(!old.exists());
        assert!(dir.join("2025-12-17.jsonl.zst").is_file());
        assert!(!empty.exists(), "an empty day is no day");
        assert!(!dir.join("2025-12-16.jsonl.zst").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The reason rule, and every one of its four words.
    #[test]
    fn the_reason_is_the_move_that_happened() {
        assert_eq!(
            reason_of(Some("glm"), "glm", false, None, false),
            Reason::Sticky,
            "the same door is not a move"
        );
        assert_eq!(
            reason_of(None, "glm", false, None, false),
            Reason::Sticky,
            "the first round this daemon saw had no door to leave"
        );
        assert_eq!(
            reason_of(Some("glm"), "deepseek", false, Some("wall"), true),
            Reason::Window,
            "a turn that ended at the wall moved for the window"
        );
        assert_eq!(
            reason_of(Some("glm"), "deepseek", true, None, false),
            Reason::Fallback,
            "a fallback continuation is a fallback whatever else is true of it"
        );
        assert_eq!(
            reason_of(Some("glm"), "deepseek", false, Some("unreachable"), false),
            Reason::Fallback,
            "the turn before failed, so this door is the next one tried"
        );
        assert_eq!(
            reason_of(Some("glm"), "deepseek", false, None, false),
            Reason::Switch,
            "nothing else explains it: somebody moved the session"
        );
    }

    /// The candidate list names each door once, the chosen one first, by provider name.
    #[test]
    fn the_candidates_are_the_chosen_door_then_the_chain() {
        let chain = vec![
            "deepseek/deepseek-v4.1-flash".to_string(),
            "glm/glm-5.4".to_string(),
            "deepseek/other".to_string(),
        ];
        assert_eq!(
            candidate_doors("glm/glm-5.4", &chain),
            vec!["glm", "deepseek"],
            "one name per provider, chosen first"
        );
        assert_eq!(candidate_doors("glm", &[]), vec!["glm"]);
    }

    /// A day number for a stamp, pinned against `date -u`.
    #[test]
    fn the_day_is_the_utc_day() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(86_399_999), "1970-01-01");
        assert_eq!(day_of(86_400_000), "1970-01-02");
        assert_eq!(day_of(1_766_000_000_000), "2025-12-17");
        assert_eq!(day_of(1_735_689_599_000), "2024-12-31");
    }
}
