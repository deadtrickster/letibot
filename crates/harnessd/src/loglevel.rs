//! The daemon's log level: one filter for every line a daemon writes to its own stderr.
//!
//! ```text
//!   warn   (default)  the daemon's warnings and its once-per-life lines: the start-up banner,
//!                     the goodbye, the alarms (memory creep, a broken bound, a throttle).
//!   info             + the idle pass's activity - what the daemon did while nothing was asked.
//!   debug            + the periodic readings: memwatch's per-minute line, its growth lines,
//!                     the large-allocation backtraces.
//! ```
//!
//! The level is a fact of the PROCESS, like the placement: it is per daemon, it dies with the
//! daemon, and a change takes effect on the next line printed - there is nothing to restart,
//! because there was nothing to reconfigure. The three doors onto it are the head's
//! `/log-level` line, the CLI's `letibot log-level session|room` verb and the `Slash` frame
//! both of those ride; all three land on [`crate::slash::log_level`], and none of them
//! persists. Persistence is one word on the line (`--persist`): it writes the level to a file
//! ([`persist_path`]) that every daemon on the box reads at start, because a level that dies
//! with the daemon is right for a diagnosis and wrong for a box that wants to be quiet.
//!
//! The lines themselves are printed by the `log_info!` and `log_debug!` macros next to the
//! `eprintln!` one in `lib.rs`: an `eprintln!` line is the warn class and prints at every
//! level, a `log_info!` line prints at `info` and `debug`, a `log_debug!` line at `debug`
//! alone. The gate is one atomic load, so it costs nothing on the hot path - the allocator
//! checks it before it captures a backtrace, which is the whole point of demoting them.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

/// The environment variable that moves the persist file, as it moves every other door.
pub const FILE_ENV: &str = "LETIBOT_LOG_LEVEL_FILE";

/// Where a persisted level lives: `$LETIBOT_LOG_LEVEL_FILE`, else `log-level` in the config
/// dir beside `providers.toml`. `None` only on a box with no config dir at all, which is a
/// box that cannot persist anything anyway.
pub fn persist_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(FILE_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    letibot_paths::config_dir().map(|d| d.join("log-level"))
}

/// The levels a line can carry, quieter first. The ordinal IS the filter: `at_least` compares
/// ordinals, so adding a level between two of these is one variant and no new rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Warnings and the once-per-life lines. The default: what the log said before this module
    /// existed, less the periodic readings.
    Warn = 0,
    /// Plus the idle pass's activity.
    Info = 1,
    /// Plus the periodic readings, backtraces included.
    Debug = 2,
}

/// The words a level answers to, in the order the verb's help lists them.
pub const WORDS: [&str; 3] = ["warn", "info", "debug"];

impl Level {
    /// The word this level is spelled with, in every answer the daemon gives.
    pub fn word(self) -> &'static str {
        match self {
            Level::Warn => "warn",
            Level::Info => "info",
            Level::Debug => "debug",
        }
    }

    /// The word as a level: one of [`WORDS`], any case, surrounded by whitespace. `None` is
    /// what every refusal quotes the valid words back at.
    pub fn parse(word: &str) -> Option<Level> {
        match word.trim().to_ascii_lowercase().as_str() {
            "warn" | "warning" => Some(Level::Warn),
            "info" | "information" => Some(Level::Info),
            "debug" => Some(Level::Debug),
            _ => None,
        }
    }
}

/// The filter, for the life of the process. `Warn` is the default: the level a daemon starts
/// on unless a persisted file says otherwise.
static LEVEL: AtomicU8 = AtomicU8::new(Level::Warn as u8);

/// What this daemon is printing now.
pub fn current() -> Level {
    match LEVEL.load(Ordering::Relaxed) {
        0 => Level::Warn,
        1 => Level::Info,
        _ => Level::Debug,
    }
}

/// Set the level and say what it was, so the answer can name the change and the daemon's own
/// log line can say `warn -> debug` rather than a bare `debug`.
pub fn set(level: Level) -> Level {
    let old = LEVEL.swap(level as u8, Ordering::Relaxed);
    match old {
        0 => Level::Warn,
        1 => Level::Info,
        _ => Level::Debug,
    }
}

/// Whether a line at `level` is printed now: the gate both macros ask, and the one the
/// allocator asks before it spends a backtrace.
pub fn at_least(level: Level) -> bool {
    current() >= level
}

/// What the persist file says, read now. `None` when there is no file to read (or no config
/// dir); `Ok` when it holds one word; `Err` when it holds something that is not a level - a
/// fault, not an absence, so the read form says so rather than reporting the default.
pub fn read_persisted() -> Option<Result<Level, String>> {
    persist_path().and_then(|path| read_persisted_at(&path))
}

/// What the file AT `path` says: the half of [`read_persisted`] that needs no environment. A
/// test hands in its own path, so testing what a persist file says no longer moves [`FILE_ENV`]
/// for the whole process and sits on a lock while it does.
pub fn read_persisted_at(path: &Path) -> Option<Result<Level, String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Err(format!("{}: {e}", path.display()))),
    };
    // The first word that is not a comment: a file an operator keeps is a file they annotate.
    let word = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .unwrap_or("");
    if word.is_empty() {
        return Some(Err(format!("{} holds no level", path.display())));
    }
    Some(
        Level::parse(word)
            .ok_or_else(|| format!("{} holds `{word}`, which is not a level", path.display())),
    )
}

/// Read the persisted level at start, if there is one. A file that cannot be read is SAID, not
/// swallowed: a daemon silently ignoring a setting the operator wrote is the defect this whole
/// module exists to end. Absent file is not a fault and says nothing.
pub fn load_persisted() {
    match read_persisted() {
        None => {}
        Some(Ok(level)) => {
            set(level);
        }
        Some(Err(why)) => eprintln!("log-level: {why} — starting on `warn`"),
    }
}

/// Write the level to the persist file, replacing whatever was there. The write is the file's
/// whole content, so a half-written line is a torn file, and a torn file is [`read_persisted`]'s
/// `Err` rather than a wrong level.
pub fn save_to(path: &Path, level: Level) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, format!("{}\n", level.word()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The level is process-wide state and these tests run in one process: the lock is what makes
    /// "the default is warn" a true sentence while they run, and every test that moves the level
    /// takes it and puts it back. The persist file is read through [`read_persisted_at`] at an
    /// explicit path, so no test in here moves the process environment.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Holds [`LOCK`] and leaves the level at `Warn`.
    struct Guard {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Guard {
        fn new() -> Guard {
            Guard {
                _lock: LOCK.lock().unwrap_or_else(|e| e.into_inner()),
            }
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            set(Level::Warn);
        }
    }

    /// The default is the level a daemon starts on: what the log said before this module
    /// existed, less the periodic readings.
    #[test]
    fn a_fresh_daemon_is_on_warn_and_warn_is_the_quietest_level() {
        // `set` is the only door, so the default is whatever the static starts at - pinned
        // here so a change to it is a decision, and every answer that names the level stays true.
        let _guard = Guard::new();
        assert_eq!(current(), Level::Warn);
        assert!(at_least(Level::Warn), "the default prints warnings");
        assert!(!at_least(Level::Info), "and not the idle pass's activity");
        assert!(!at_least(Level::Debug), "nor the periodic readings");
    }

    /// A switch is live and total: every level's lines follow the new word at once, and the
    /// old word is remembered so the answer can say `warn -> debug`.
    #[test]
    fn a_switch_moves_every_level_at_once_and_names_what_it_was() {
        let _guard = Guard::new();
        let old = set(Level::Debug);
        assert_eq!(old, Level::Warn, "the default it moved from");
        assert!(at_least(Level::Debug), "debug prints everything");
        let old = set(Level::Info);
        assert_eq!(old, Level::Debug, "and back again names the move");
        assert!(at_least(Level::Info));
        assert!(
            !at_least(Level::Debug),
            "info is quiet about the periodic readings"
        );
    }

    /// The words are the words: one of [`WORDS`], any case, and nothing else - a refusal quotes
    /// the valid list back at whatever was typed.
    #[test]
    fn a_level_is_one_of_the_three_words_and_nothing_else() {
        for w in WORDS {
            let want = match w {
                "warn" => Level::Warn,
                "info" => Level::Info,
                _ => Level::Debug,
            };
            assert_eq!(Level::parse(w), Some(want), "`{w}` is a level");
        }
        assert_eq!(
            Level::parse(" DEBUG "),
            Some(Level::Debug),
            "case and whitespace fold"
        );
        assert_eq!(Level::parse("verbose"), None);
        assert_eq!(Level::parse(""), None);
        assert_eq!(
            Level::parse("off"),
            None,
            "there is no silence level: the log keeps its alarms"
        );
    }

    /// A persisted level is one word in a file, read back as written, and a file that holds
    /// something else is a fault the read form says rather than a default it hides.
    #[test]
    fn a_persisted_file_round_trips_and_a_broken_one_says_so() {
        let _guard = Guard::new();
        let dir = letibot_sessionlog::testing::scratch_root().join(format!(
            "loglevel-persist-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let path = dir.join("log-level");
        save_to(&path, Level::Debug).expect("the write");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "debug\n",
            "the file is the word and nothing else"
        );
        // The round trip is through the file itself: `read_persisted_at` names the path, so the
        // persist-file door of the process is not this test's to move.
        match read_persisted_at(&path) {
            Some(Ok(Level::Debug)) => {}
            other => panic!("the persisted level read back: {other:?}"),
        }
        std::fs::write(&path, "nonsense\n").expect("a broken file");
        match read_persisted_at(&path) {
            Some(Err(why)) => assert!(why.contains("not a level"), "{why}"),
            other => panic!("a broken file is a fault, not an absence: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
