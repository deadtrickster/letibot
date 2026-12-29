//! The last copy of a `leticode.toml` level that parsed cleanly.
//!
//! A parse error must not cost every caller the whole level: one typo in a file a newer build
//! wrote would take providers, seat defaults and models with it. A clean parse is kept both
//! in memory (the running process never drops what it already had) and on disk under
//! `<data dir>/config-good/`: `user.toml` for the fixed user path and `project-<sha16>.toml` for a
//! project file (one per source path, so two checkouts cannot evict each other), each beside a
//! `.json` sidecar naming the source path, its mtime, the sha256 of its bytes and when the copy
//! was captured. A failure uses the in-memory copy, else the on-disk one; only a level with no
//! good copy at all runs on defaults.
//!
//! Every fallback is loud and said once per distinct error: a warning naming the file, the line,
//! the key and what was kept. The user's own file is never opened for writing - the good copy is
//! this box's cache, under its data directory.
//!
//! That cache is the config, keys included, so the copy, its sidecar and their directory are
//! created 0600 and 0700 rather than at the umask, and a copy an older build left group- or
//! world-readable is tightened by the next load and said once.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{LeticodeConfig, Level};

/// A path that moves the good-copy directory, for a test that must not touch the box's cache.
pub const GOOD_DIR_ENV: &str = "LETIBOT_CONFIG_GOOD_DIR";

/// What a level's settings in force came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// The file parsed as it stands.
    File,
    /// The file did not parse and the settings from an earlier clean parse were kept.
    LastGood { from: String },
    /// The file did not parse and there was no good copy, so the level is the built-in default.
    Defaults,
}

/// One level's answer: the settings in force, the warnings this read owes the reader (only on
/// the first read of a distinct error), the parse error when there was one, and what was kept.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub config: LeticodeConfig,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    pub kept: Kept,
}

/// What was last parsed cleanly, in memory for this process.
#[derive(Clone)]
struct Good {
    config: LeticodeConfig,
    sha256: String,
    mtime: u64,
    saved_at: u64,
}

/// The on-disk sidecar beside the `.toml` good copy.
#[derive(serde::Serialize, serde::Deserialize)]
struct Meta {
    path: String,
    mtime: u64,
    sha256: String,
    saved_at: u64,
}

static MEMORY: OnceLock<Mutex<BTreeMap<PathBuf, Good>>> = OnceLock::new();
static WARNED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();

/// The user level's effective answer: the file when it parses, else the last good copy, else the
/// built-in defaults with the warning saying so.
pub fn load_user_keeping_last_good() -> Loaded {
    load_keeping_last_good(&crate::user_path(), Level::User)
}

/// One level's effective load. See [`Loaded`] and the module note.
pub fn load_keeping_last_good(path: &Path, level: Level) -> Loaded {
    // Absent is `Ok` with the built-in defaults, exactly as `load_as` has it: nothing failed.
    if !path.is_file() {
        return Loaded {
            config: LeticodeConfig::default(),
            warnings: Vec::new(),
            error: None,
            kept: Kept::File,
        };
    }
    let key = canonical(path);
    // A copy or a directory an older build left readable by other accounts is tightened here and
    // said once, before anything else about this level is answered.
    let hardened = harden(level, &key);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            let why = format!("{}: {e}", path.display());
            return with_mode_warning(fell_back(path, level, &key, why), hardened);
        }
    };
    match LeticodeConfig::parse_text(&text, path, level) {
        Ok(config) => {
            let sha256 = crate::sha256_hex(text.as_bytes());
            let previous = memory()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .cloned();
            let unchanged = previous
                .as_ref()
                .is_some_and(|old| old.sha256 == sha256 && copy_present(level, &key));
            let good = Good {
                config: config.clone(),
                sha256,
                mtime: mtime_secs(path),
                saved_at: previous.map_or_else(now_secs, |old| old.saved_at),
            };
            remember(key.clone(), good.clone());
            if !unchanged {
                write_copy(level, &key, &text, &good);
            }
            with_mode_warning(
                Loaded {
                    config,
                    warnings: Vec::new(),
                    error: None,
                    kept: Kept::File,
                },
                hardened,
            )
        }
        Err(why) => with_mode_warning(fell_back(path, level, &key, why), hardened),
    }
}

/// What a tightened copy or directory owes the reader, kept ahead of any fallback warning so the
/// security fact is not buried by the parse one.
fn with_mode_warning(mut loaded: Loaded, hardened: Option<String>) -> Loaded {
    if let Some(w) = hardened {
        loaded.warnings.insert(0, w);
    }
    loaded
}

/// The copies, their sidecar and the directory holding them are the operator's config, keys
/// included. A build that wrote them with `std::fs::write` left them at the umask's 0664 and the
/// directory at 0775, readable and editable by any other account on the box. Take those bits off
/// what is there and say once, in one line, what was changed. `None` when everything already was
/// private, which is every load after the first and every load on a box that wrote its own copies.
fn harden(level: Level, key: &Path) -> Option<String> {
    let (copy, meta) = paths_for(level, key)?;
    let dir = copy.parent()?;
    let mut loose: Vec<String> = Vec::new();
    let name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.display().to_string())
    };
    if let Ok(Some(was)) = letibot_paths::make_private(dir, letibot_paths::PRIVATE_DIR) {
        loose.push(format!("{} {was:04o}", name(dir)));
    }
    for p in [copy.as_path(), meta.as_path()] {
        if let Ok(Some(was)) = letibot_paths::make_private(p, letibot_paths::PRIVATE_FILE) {
            loose.push(format!("{} {was:04o}", name(p)));
        }
    }
    if loose.is_empty() {
        return None;
    }
    Some(format!(
        "{}: last-good copy readable by others ({}) - made private",
        dir.display(),
        loose.join(", ")
    ))
}

/// Clear the in-memory last-good copies and the already-warned set, so a test can play a fresh
/// process in one process. Nothing in a running daemon calls this.
pub fn forget_last_good() {
    memory().lock().unwrap_or_else(|e| e.into_inner()).clear();
    warned().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn fell_back(path: &Path, level: Level, key: &Path, why: String) -> Loaded {
    let detail = describe(path, &why);
    let from_memory = memory()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .cloned();
    let good = match from_memory {
        Some(good) => Some(good),
        None => read_copy(level, path, key).inspect(|good| {
            remember(key.to_path_buf(), good.clone());
        }),
    };
    match good {
        Some(good) => {
            let from = hhmm(good.saved_at);
            let warning = format!(
                "{}: {detail} — kept the settings from {from}; fix or remove the line",
                path.display()
            );
            let warnings = if first_time(key, &why) {
                vec![warning]
            } else {
                Vec::new()
            };
            Loaded {
                config: good.config,
                warnings,
                error: Some(why),
                kept: Kept::LastGood { from },
            }
        }
        None => {
            let warning = format!(
                "{}: {detail} — no good copy to keep, so the built-in defaults are in force; \
                 fix or remove the line",
                path.display()
            );
            let warnings = if first_time(key, &why) {
                vec![warning]
            } else {
                Vec::new()
            };
            Loaded {
                config: LeticodeConfig::default(),
                warnings,
                error: Some(why),
                kept: Kept::Defaults,
            }
        }
    }
}

/// The parse error as one line, the path already named by the warning around it, and a leading
/// `235: ` read as `line 235: ` so both error shapes say "line".
fn describe(path: &Path, why: &str) -> String {
    let prefix = format!("{}:", path.display());
    let rest = why
        .strip_prefix(&prefix)
        .map(str::trim_start)
        .unwrap_or(why);
    let flat = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((num, tail)) = flat.split_once(": ")
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit())
    {
        return format!("line {num}: {tail}");
    }
    flat
}

/// The first read of one distinct error is the one that warns; the same error read again by a
/// session open, a compaction or a refresh is the same fact.
fn first_time(key: &Path, why: &str) -> bool {
    let id = format!("{}|{}", key.display(), crate::sha256_hex(why.as_bytes()));
    warned()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id)
}

fn memory() -> &'static Mutex<BTreeMap<PathBuf, Good>> {
    MEMORY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn warned() -> &'static Mutex<BTreeSet<String>> {
    WARNED.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn remember(key: PathBuf, good: Good) {
    memory()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, good);
}

/// The good-copy directory: `$LETIBOT_CONFIG_GOOD_DIR` when a test names one, else
/// `<data dir>/config-good`. A debug process is kept out of the operator's own
/// `~/.local/share/letibot`, as a test must never write the cache into the box's home; a test
/// with its own `$XDG_DATA_HOME` or a release daemon writes normally.
fn good_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(GOOD_DIR_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let data = letibot_paths::data_dir()?;
    let dir = data.join("config-good");
    if let Some(home) = std::env::var_os("HOME") {
        let real = PathBuf::from(home).join(".local/share/letibot");
        if dir.starts_with(&real) && letibot_paths::refuses_default_store() {
            return None;
        }
    }
    Some(dir)
}

fn paths_for(level: Level, key: &Path) -> Option<(PathBuf, PathBuf)> {
    let stem = match level {
        Level::User => "user".to_string(),
        // One project file per path: a box has many checkouts, and a single `project.toml` here
        // would let one workspace's clean read evict another's good copy.
        Level::Project => format!(
            "project-{}",
            &crate::sha256_hex(key.to_string_lossy().as_bytes())[..16]
        ),
        Level::Flag | Level::Builtin => return None,
    };
    let dir = good_dir()?;
    Some((
        dir.join(format!("{stem}.toml")),
        dir.join(format!("{stem}.json")),
    ))
}

fn copy_present(level: Level, key: &Path) -> bool {
    paths_for(level, key).is_some_and(|(copy, meta)| copy.is_file() && meta.is_file())
}

fn write_copy(level: Level, key: &Path, text: &str, good: &Good) {
    let Some((copy_path, meta_path)) = paths_for(level, key) else {
        return;
    };
    let Some(dir) = copy_path.parent() else {
        return;
    };
    // The directory holds copies of a config file, so it is 0700 from its first byte.
    if letibot_paths::create_private_dir(dir).is_err() {
        return;
    }
    let meta = Meta {
        path: key.display().to_string(),
        mtime: good.mtime,
        sha256: good.sha256.clone(),
        saved_at: good.saved_at,
    };
    let Ok(meta_text) = serde_json::to_string_pretty(&meta) else {
        return;
    };
    // The copy first, the sidecar second: a reader that finds no sidecar ignores an unpaired copy.
    if write_atomic(&copy_path, text.as_bytes()).is_ok() {
        let _ = write_atomic(&meta_path, meta_text.as_bytes());
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{n}", std::process::id()));
    // Created at 0600 rather than at the umask and chmodded afterwards: the bytes are the
    // operator's config, and a rename that fails leaves this file where it stands.
    letibot_paths::write_private(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// The on-disk good copy for this level, when it is this source file's and its bytes still hash
/// to the sha the sidecar recorded.
fn read_copy(level: Level, path: &Path, key: &Path) -> Option<Good> {
    let (copy, meta_path) = paths_for(level, key)?;
    let meta: Meta = serde_json::from_str(&std::fs::read_to_string(&meta_path).ok()?).ok()?;
    if canonical(Path::new(&meta.path)) != key {
        return None;
    }
    let text = std::fs::read_to_string(&copy).ok()?;
    if crate::sha256_hex(text.as_bytes()) != meta.sha256 {
        return None;
    }
    let config = LeticodeConfig::parse_text(&text, path, level).ok()?;
    Some(Good {
        config,
        sha256: meta.sha256,
        mtime: meta.mtime,
        saved_at: meta.saved_at,
    })
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn mtime_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `HH:MM` in the operator's own clock, or `?` when the clock cannot be read.
fn hhmm(secs: u64) -> String {
    let secs = secs as libc::time_t;
    // SAFETY: `localtime_r` writes into `tm` and reads `secs`; both are owned here.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if ok {
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    } else {
        "?".into()
    }
}
