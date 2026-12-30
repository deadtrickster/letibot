//! Whose run a path or a pid belongs to, so a door refuses to take somebody else's.
//!
//! `rcheck-iso` leaves a checkout and a target dir on the box it checks on, one pair per run. A
//! model that believes a run is its own can ask the door to `kill -9` and `rm -rf` it, and on
//! 2026-12-30 a package did exactly that twice to another seat's run, once labelling it "own run";
//! only a person reading the asks stopped it. This is the fact the door was missing: which session
//! started which run, on which box, and what the run's paths and processes are.
//!
//! The record is written where a run starts — [`crate::exec::HostProcesses::spawn`], the one place a
//! process begins, so `bash`, the `host` door and a fanout branch are all covered by one hook — into
//! one file per box that every gate on that box reads. A record older than [`STALE`] claims
//! nothing, which is the age at which `rcheck-iso.sh` itself treats another run's directories as
//! left behind. See `docs/check-run-ownership.md`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use letibot_metrics::now_ms;
use serde::{Deserialize, Serialize};

use crate::intent::{Baseline, Intent};

/// The checkout a check run pushes its branch into, and the red/green recipe's per-run checkout.
pub const CHECKOUT_PREFIX: &str = "letibot-check-";
/// The target dir one check run builds in.
pub const TARGET_PREFIX: &str = "target-chk-";
/// The programs that start a check run: `<worktree> <ip> <host-key alias> <crates>`.
pub const RUN_STARTERS: [&str; 3] = ["rcheck-iso.sh", "rcheck-iso", "rcheck.sh"];
/// The age at which a run stops being anybody's live work. Six hours, because that is the age at
/// which `rcheck-iso.sh` deletes ANOTHER run's leftover directories, and a claim older than the
/// thing that would have cleaned the run up is a claim about a run that is gone.
pub const STALE: Duration = Duration::from_secs(6 * 60 * 60);
/// The ledger's name in letibot's data directory: one file per box, every session and every daemon
/// on it reading the same one.
pub const LEDGER: &str = "check-runs.jsonl";
/// The box a call that names no `ssh` aims at, and the box a run lives on when nothing named one.
pub const LOCAL: &str = "local";
/// Above this size the ledger is rewritten with its live records instead of appended to.
const COMPACT_AT: u64 = 256 * 1024;
/// The data disk `rcheck-iso.sh` puts a target dir on where a box has one. Both spellings go in the
/// record because the reader is a refusal sentence, not a filesystem.
const DATA_DISKS: [&str; 1] = ["/mnt/nvme8/letibot"];

/// One run, as the ledger keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Run {
    /// The run id: `RCHECK_ID` as the command spelled it, or the id the script mints for itself.
    pub run: String,
    /// The session that started it. The whole refusal is about this field.
    pub owner: String,
    /// Every spelling of the box the run's PATHS live on: the ip and the host-key alias a
    /// `rcheck-iso` line carries, or [`LOCAL`] when the command named no machine.
    pub boxes: Vec<String>,
    /// The paths the run owns on those boxes, as far as they can be spelled from here.
    pub paths: Vec<String>,
    /// The processes of it this box saw. Always this box's: a remote pid is not known here.
    pub pids: Vec<u32>,
    /// When it started, in the tree's one millisecond.
    pub at_ms: u64,
    /// True when the id was not in the command and is inferred from the spawn. A refusal says so:
    /// an inferred claim is a weaker one, and the reader should know which they are looking at.
    pub derived: bool,
    /// The line that started it, for the reader who has to decide whether the record is right.
    pub command: String,
}

impl Run {
    pub fn is_live(&self, at_ms: u64) -> bool {
        !self.run.is_empty()
            && !self.owner.is_empty()
            && at_ms.saturating_sub(self.at_ms) <= STALE.as_millis() as u64
    }
}

/// The ledger file, in letibot's data directory: shared by every session and every daemon of this
/// user, which is what lets one session's gate know about another's run.
pub fn ledger_file() -> PathBuf {
    crate::lifecycle::data_dir().join(LEDGER)
}

/// Cheap enough to run before the file is opened: a command that names no run starter and no check
/// directory cannot start one, and most commands are that.
pub fn could_start(command: &str) -> bool {
    command.contains("rcheck") || command.contains(CHECKOUT_PREFIX)
}

/// The run a command STARTS, when it starts one: a `rcheck-iso` line, or the `git init` of a
/// per-run checkout. Nothing else — a command that merely reads or lists a run's directory must
/// not claim it, or the first seat to run `ls` would own every run on the box.
pub fn started(command: &str, owner: &str, at_ms: u64, pid: u32) -> Option<Run> {
    let words = split(command);
    let (run, derived) = match explicit_id(&words) {
        Some(id) => (id, false),
        None => (format!("{}-{pid}", at_ms / 1000), true),
    };
    if let Some(at) = words.iter().position(|w| is_starter(w)) {
        let pos: Vec<&str> = positional(&words[at + 1..]);
        // `rcheck-iso <worktree> <ip> <alias> <crates>`: both spellings of the box, so a later
        // `ssh` under either one is recognised as the same machine. Only a line with the whole
        // usage names one: a shorter one has a crate list where the address would be, and a run
        // with no machine in the line is a run on this one.
        let mut boxes: Vec<String> = if pos.len() >= 3 {
            [pos.get(1), pos.get(2)]
                .into_iter()
                .flatten()
                .filter_map(|s| plausible_host(s))
                .collect()
        } else {
            Vec::new()
        };
        if boxes.is_empty() {
            boxes.push(LOCAL.to_string());
        }
        let mut paths = vec![format!("~/{CHECKOUT_PREFIX}{run}")];
        paths.extend(
            DATA_DISKS
                .iter()
                .map(|d| format!("{d}/{TARGET_PREFIX}{run}")),
        );
        paths.push(format!("~/{TARGET_PREFIX}{run}"));
        return Some(Run {
            run,
            owner: owner.to_string(),
            boxes,
            paths,
            pids: vec![pid],
            at_ms,
            derived,
            command: clip(command),
        });
    }
    // The red/green recipe: one checkout per run, made by hand. `git init` is the start of it.
    if words.iter().any(|w| base(w) == "git")
        && let Some(path) = words.iter().find(|w| w.contains(CHECKOUT_PREFIX))
        && let Some(id) = path
            .rsplit(CHECKOUT_PREFIX)
            .next()
            .filter(|id| plausible_id(id))
    {
        return Some(Run {
            run: id.to_string(),
            owner: owner.to_string(),
            boxes: vec![LOCAL.to_string()],
            paths: vec![path.to_string()],
            pids: vec![pid],
            at_ms,
            derived: false,
            command: clip(command),
        });
    }
    None
}

/// Where the records go and whose they are. The daemon wires one per session; a host with no
/// writer records nothing, which is the state every session was in before this existed.
#[derive(Debug, Clone)]
pub struct Writer {
    pub owner: String,
    pub file: PathBuf,
}

impl Writer {
    /// Record the run this command starts, if it starts one. A failed write is said on stderr and
    /// the command runs anyway: the record is the first line of defence, not the only one, and a
    /// box with a read-only data directory must not stop every build.
    pub fn note(&self, command: &str, pid: u32) {
        if !could_start(command) {
            return;
        }
        let at = now_ms();
        let Some(run) = started(command, &self.owner, at, pid) else {
            return;
        };
        if let Err(e) = append(&self.file, &run, at) {
            eprintln!("letibot: {}: {e}", self.file.display());
        }
    }
}

/// Every live record, oldest first. A line that does not parse is skipped: this file is read by
/// gates, and one line from a newer build must not cost a box its knowledge of the other runs.
pub fn read(file: &Path, at_ms: u64) -> Vec<Run> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let mut runs: Vec<Run> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Run>(l).ok())
        .filter(|r| r.is_live(at_ms))
        .collect();
    runs.sort_by_key(|r| r.at_ms);
    runs
}

/// Append one record, compacting the file when it has grown past [`COMPACT_AT`] — which drops the
/// records [`STALE`] already made worth nothing.
pub fn append(file: &Path, run: &Run, at_ms: u64) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let keep: Vec<Run> = read(file, at_ms)
        .into_iter()
        .filter(|r| r != run)
        .chain(std::iter::once(run.clone()))
        .collect();
    let append_to = std::fs::metadata(file).is_ok_and(|m| m.len() <= COMPACT_AT);
    if append_to {
        let mut bytes = serde_json::to_vec(run).map_err(std::io::Error::other)?;
        bytes.push(b'\n');
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        f.write_all(&bytes)?;
        // A record that did not reach the disk is a record another session's gate never saw.
        f.sync_all()
    } else {
        let mut text = String::new();
        for r in keep {
            text.push_str(&serde_json::to_string(&r).map_err(std::io::Error::other)?);
            text.push('\n');
        }
        std::fs::write(file, text)
    }
}

/// What a call is about to destroy or signal, and at which box, as far as the ledger can use it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Threat {
    /// The words a destroy is aimed at, spelled as the command spelled them.
    pub targets: Vec<String>,
    /// The pids a `kill` names.
    pub pids: Vec<u32>,
    /// The patterns a `pkill`/`killall` names, for the run id they may carry.
    pub patterns: Vec<String>,
    /// The boxes the call aims at, or [`LOCAL`].
    pub boxes: Vec<String>,
}

impl Threat {
    /// `None` when the call destroys and signals nothing — most of them — which is the reason the
    /// ledger file is not opened for a `git status`.
    pub fn of(command: &str, reading: &Baseline) -> Option<Threat> {
        let destroys = reading.intents.contains(&Intent::Destroy);
        let signals = reading.intents.contains(&Intent::ProcessControl);
        if !destroys && !signals {
            return None;
        }
        let mut t = Threat {
            targets: reading
                .scoped
                .iter()
                .filter(|s| s.intent == Intent::Destroy)
                .map(|s| s.target.clone())
                .filter(|s| s != crate::intent::UNRESOLVED_TARGET)
                .collect(),
            pids: Vec::new(),
            patterns: Vec::new(),
            boxes: boxes_of(command),
        };
        if signals {
            signalled(command, &mut t.pids, &mut t.patterns);
        }
        if destroys {
            // A glob over every run's directory is the one destroy the grammar cannot place: layer A
            // hands back an unresolved target for it. It is also one of the three ways the incident
            // was spelled, so the wildcards are read from the words themselves.
            for w in split(command) {
                let w = w.trim_matches('"').trim_matches('\'');
                if is_wildcard(w) && !t.patterns.iter().any(|p| p == w) {
                    t.patterns.push(w.to_string());
                }
            }
        }
        if t.targets.is_empty() && t.pids.is_empty() && t.patterns.is_empty() {
            return None;
        }
        Some(t)
    }
}

/// The run a call would take, and the sentence the gate refuses with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub run: Run,
    /// What the call named that belongs to it: a path, a pid, or a wildcard.
    pub hit: String,
}

impl Violation {
    /// The refusal. It names the owner, because the whole point is that the asker is told whose
    /// work it was about to remove and not merely that something said no.
    pub fn said(&self) -> String {
        let age = now_ms().saturating_sub(self.run.at_ms) / 60_000;
        format!(
            "run {} belongs to session {}{}, not to this one: {}. Recorded {} min ago from `{}`. \
             Nothing was killed or removed. Ask that session to stop its own run, or the operator \
             can do it outside this session.",
            self.run.run,
            self.run.owner,
            if self.run.derived {
                " (the id was inferred from the spawn, not named in the command)"
            } else {
                ""
            },
            self.hit,
            age,
            self.run.command,
        )
    }
}

/// Which live record of ANOTHER session this call would take. The three ways a record is matched
/// are the three ways the incident was spelled: the run's own path, a wildcard over every run's
/// directory, and a signal aimed at the run's process.
pub fn hit(runs: &[Run], me: &str, threat: &Threat) -> Option<Violation> {
    for r in runs {
        if r.owner == me || !r.is_live(now_ms()) {
            continue;
        }
        if let Some(pid) = threat.pids.iter().find(|p| r.pids.contains(p)) {
            return Some(Violation {
                run: r.clone(),
                hit: format!("process {pid} is the one this box started for it"),
            });
        }
        if !same_box(&r.boxes, &threat.boxes) {
            continue;
        }
        for t in threat.targets.iter().chain(threat.patterns.iter()) {
            if t.contains(&r.run) {
                return Some(Violation {
                    run: r.clone(),
                    hit: format!("`{t}` names that run"),
                });
            }
            if is_wildcard(t) {
                return Some(Violation {
                    run: r.clone(),
                    hit: format!("`{t}` is a wildcard over every run's directory on this box"),
                });
            }
        }
    }
    None
}

/// Is `name` one of the doors this rule reads: a shell line the harness runs. The `host` door is
/// the one the incident came out of; `bash` is the same hole for a seat whose tools already run
/// here, and a rule that covered one and not the other would be a rule nobody could rely on.
pub fn is_door(name: &str) -> bool {
    name == "bash" || name == crate::builtins::host::HOST_TOOL
}

/// The box a command aims at: every `ssh` destination it names, or [`LOCAL`]. Only the first
/// destination of a line with several is read, which can only lose a match, never invent one.
fn boxes_of(command: &str) -> Vec<String> {
    match crate::exec::predicate::ssh_in(command) {
        Some((dest, _)) => plausible_host(&dest)
            .map(|b| vec![b])
            .unwrap_or_else(|| vec![LOCAL.to_string()]),
        None => vec![LOCAL.to_string()],
    }
}

fn same_box(recorded: &[String], aimed: &[String]) -> bool {
    recorded
        .iter()
        .any(|r| aimed.iter().any(|a| normalize_box(r) == normalize_box(a)))
}

/// One box, in the spelling both sides of the ledger agree on: no user, no port, no domain, lower
/// case. An address is kept whole — its first label is `192`, and every address on the box would
/// otherwise be the same box.
pub fn normalize_box(s: &str) -> String {
    let s = s.trim().trim_end_matches('/');
    let s = s.rsplit('@').next().unwrap_or(s);
    let s = match s.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !h.is_empty() => h,
        _ => s,
    };
    let s = s.to_ascii_lowercase();
    if is_address(&s) {
        return s;
    }
    s.split('.').next().unwrap_or(&s).to_string()
}

fn is_address(s: &str) -> bool {
    s.contains(':')
        || (s.matches('.').count() == 3
            && s.split('.')
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())))
}

/// A run id, or a path that could hold one: nothing but the characters an id is made of.
fn plausible_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() >= 4
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn plausible_host(s: &str) -> Option<String> {
    let s = s.trim().trim_matches('"').trim_matches('\'');
    if s.contains('$') || s.contains('/') || s.is_empty() {
        return None;
    }
    let n = normalize_box(s);
    (n != LOCAL && plausible_id(&n)).then_some(n)
}

/// An explicit `RCHECK_ID=<id>`, the spelling that carries no inference at all.
fn explicit_id(words: &[String]) -> Option<String> {
    words.iter().find_map(|w| {
        w.trim_start_matches("env ")
            .strip_prefix("RCHECK_ID=")
            .map(|v| v.trim_matches('"').trim_matches('\''))
            .filter(|v| plausible_id(v))
            .map(str::to_string)
    })
}

fn is_starter(word: &str) -> bool {
    RUN_STARTERS.contains(&base(word))
}

/// A path or a glob that covers EVERY run's directory rather than one: the `rm -rf
/// ~/letibot-check-*` that takes the box's other sessions' checkouts with it.
fn is_wildcard(target: &str) -> bool {
    let t = target.trim_matches('"').trim_matches('\'');
    ["*", "?", "["].iter().any(|g| {
        t.contains(&format!("{CHECKOUT_PREFIX}{g}")) || t.contains(&format!("{TARGET_PREFIX}{g}"))
    })
}

/// The pids a `kill` names and the patterns a `pkill`/`killall` names. Layer A places paths, not
/// pids, so this is its own reading of the words after the signal verb: a whitespace split is
/// enough here, because a missed candidate loses a match and a wrong one is not possible — a pid
/// is a bare number, and a pattern is only ever compared against a run id.
fn signalled(command: &str, pids: &mut Vec<u32>, patterns: &mut Vec<String>) {
    let words = split(command);
    for (i, w) in words.iter().enumerate() {
        let verb = base(w);
        let kill = matches!(verb, "kill" | "pkill" | "killall");
        if !kill {
            continue;
        }
        for arg in &words[i + 1..] {
            let a = arg.trim_matches('"').trim_matches('\'');
            if matches!(a, ";" | "&&" | "||" | "|" | "&" | "\n") || a.is_empty() {
                break;
            }
            if a.starts_with('-') {
                continue;
            }
            if verb == "kill" {
                if let Ok(p) = a.parse::<u32>() {
                    pids.push(p);
                }
            } else if !a.contains('=') {
                patterns.push(a.to_string());
            }
        }
    }
}

/// The basename of a word: `/home/u/bin/rcheck-iso.sh` starts a run like `rcheck-iso.sh` does.
fn base(word: &str) -> &str {
    word.trim_matches('"')
        .trim_matches('\'')
        .rsplit('/')
        .next()
        .unwrap_or(word)
}

/// Positional arguments: past the flags, the assignments and the separators.
fn positional(words: &[String]) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for w in words {
        let a = w.as_str();
        if matches!(a, ";" | "&&" | "||" | "|" | "&" | "\n" | "(" | ")") {
            break;
        }
        if a.starts_with('-') || a.contains('=') {
            continue;
        }
        out.push(a.trim_matches('"').trim_matches('\''));
    }
    out
}

/// A split on whitespace with the shell's separators kept as words of their own, so a scan can
/// stop at one. This is not the shell's grammar and is only ever used over bare words.
fn split(command: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, ' ' | '\t' | '\n') {
            if !token.is_empty() {
                out.push(std::mem::take(&mut token));
            }
            continue;
        }
        if matches!(c, ';' | '|' | '&' | '(' | ')') {
            if !token.is_empty() {
                out.push(std::mem::take(&mut token));
            }
            // `&&` and `||` are one separator each; a single `|` or `&` is its own.
            if chars.peek().is_some_and(|n| *n == c) {
                chars.next();
                out.push(format!("{c}{c}"));
            } else {
                out.push(c.to_string());
            }
            continue;
        }
        token.push(c);
    }
    if !token.is_empty() {
        out.push(token);
    }
    out
}

/// The recorded line bounded, because it goes into a refusal sentence a person reads.
fn clip(s: &str) -> String {
    const MAX: usize = 200;
    if s.len() <= MAX {
        return s.to_string();
    }
    let mut end = MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests;
