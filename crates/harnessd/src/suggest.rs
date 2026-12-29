//! The next-session suggestions (`docs/suggest-next.md`): offers read off the facts the box
//! already keeps — ready rows on gone boards, open rows in `TODO.md` and `docs/TODO*.md`, gates
//! that went red with nobody left to work them, and follow-ups in a `gap*.md`. The engine is pure
//! over [`SuggestFacts`], so the daemon, the bridge and a test all read the same offers.
//!
//! Nothing here starts a session. An offer is a read.

use std::path::PathBuf;

use letibot_sessionlog::event::Suggestion;
use letibot_tokencore::store::Store;

#[cfg(test)]
mod tests;

/// Everything the engine reads, gathered by the caller: the daemon has its store and its own live
/// ids, the bridge has the store and the fleet's, and a test has fixtures.
pub struct SuggestFacts<'a> {
    pub store: &'a Store,
    /// The live session ids. A live session works its own board, so a ready row on one is not
    /// unclaimed work and is not offered.
    pub live: &'a [String],
    /// Workspace roots whose `TODO.md`, `docs/TODO*.md` and `docs/gap*.md` are read.
    pub roots: &'a [PathBuf],
    /// Extra directories scanned for `gap*.md`: the operator's design dir, through [`gap_dirs`].
    pub gap_dirs: &'a [PathBuf],
    /// The clock the ages are measured against, so a test can fix it.
    pub now_ms: u64,
    /// How many offers to return, best first.
    pub n: usize,
    /// The box's default model, named the way a new session would get it.
    pub model_default: &'a str,
    /// The strong model for a row that names heavy ground, `None` when the caller has no model
    /// stronger than the default.
    pub model_heavy: Option<&'a str>,
}

/// The offers, ranked: `blocks` descending, then age descending (the oldest fact first), then id
/// for a total order a second read agrees with. Then `take(n)`.
pub fn suggestions(_f: &SuggestFacts) -> Vec<Suggestion> {
    // RED FIRST: the four sources and the rank land in the next commit.
    Vec::new()
}

/// The directories `LETIBOT_GAP_DIRS` names: colon-separated, `~` expanded. The code never
/// hard-names an operator's home; this door is how they hand one over.
pub fn gap_dirs() -> Vec<PathBuf> {
    gap_dirs_from(
        std::env::var("LETIBOT_GAP_DIRS")
            .unwrap_or_default()
            .as_str(),
    )
}

/// [`gap_dirs`] on a spelled-out value, so the rule is testable without the environment. A bare
/// `~` is dropped: the home itself holds a thousand markdown files and is not a gap dir.
pub fn gap_dirs_from(value: &str) -> Vec<PathBuf> {
    value
        .split(':')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .filter_map(|d| match d.strip_prefix('~') {
            None => Some(PathBuf::from(d)),
            Some(rest) => {
                let rest = rest.trim_start_matches('/');
                if rest.is_empty() {
                    return None;
                }
                let home = std::env::var("HOME").unwrap_or_default();
                if home.is_empty() {
                    return None;
                }
                Some(PathBuf::from(home).join(rest))
            }
        })
        .collect()
}
