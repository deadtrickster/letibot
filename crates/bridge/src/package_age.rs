//! What one seat knows about the age of each package it drives: the items it has handed it, when
//! the first one landed, when the package last turned, and which stall it has already told the
//! operator about.
//!
//! The numbers and the sentences are `letibot_tools::lifecycle`'s - its `item_refusal` and
//! `stall_of` - and this is the ledger that holds the stamps a door needs to judge with. It lives
//! here, in the bridge, because the seat is the manager: it is the one that hands a package its
//! items, and the one whose head sees the package turn.
//!
//! It is this process's own. A bridge that restarts has forgotten what it handed out, which costs a
//! cap that starts again - and not the alert, whose clock is the package's turn, read from the heads
//! the new bridge holds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use letibot_tokencore::store::OwnerRow;
use letibot_tools::lifecycle::{
    ClosingSoon, ItemRefusal, PACKAGE_SILENCE_ALERT_MS, Stall, closing_soon, item_refusal, now_ms,
    stall_of,
};

/// What the seat knows of one package it opened.
#[derive(Debug, Clone)]
struct Entry {
    /// The items it has taken. The brief that opened the package is the first.
    items: usize,
    /// When that first item landed: the window's start.
    first_item_ms: i64,
    /// The last instant the seat saw its turn running, or the brief that started one.
    last_turn_ms: i64,
    /// Its tree, which is where the push is read from.
    worktree: Option<PathBuf>,
    /// The `due_ms` of the stall the seat has already raised. The same instant is the same alert,
    /// so a pass that runs again a minute later says nothing; a turn or a push moves it, and the
    /// next stall is a new one.
    told_about: Option<i64>,
    /// The `closes_at` of the hard bound the seat has already told the operator about. Same rule:
    /// the same instant is the same news, and a reopen re-stamps `live_since_ms` so the next one is
    /// news again.
    told_close: Option<i64>,
}

/// The seat's ledger of the packages it opened. Every method is a stamp or a judgement over the
/// stamps; none of them reaches outside this process.
#[derive(Debug, Default)]
pub struct Ledger {
    entries: Mutex<HashMap<String, Entry>>,
}

impl Ledger {
    pub fn new() -> Ledger {
        Ledger::default()
    }

    /// A package this seat opened with a brief: item one, and the clock that goes with it.
    pub fn opened(&self, session: &str, worktree: Option<PathBuf>) {
        let now = now_ms();
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                session.to_string(),
                Entry {
                    items: 1,
                    first_item_ms: now,
                    last_turn_ms: now,
                    worktree,
                    told_about: None,
                    told_close: None,
                },
            );
    }

    /// Whether this package may be handed one more item: [`letibot_tools::lifecycle::item_refusal`]
    /// over its stamps. A session this seat did not open answers `None` - it is not this seat's
    /// package to cap.
    pub fn refuses_item(&self, session: &str) -> Option<ItemRefusal> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let e = g.get(session)?;
        item_refusal(e.items, Some(e.first_item_ms), now_ms())
    }

    /// The item went in.
    pub fn took_item(&self, session: &str) {
        if let Some(e) = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(session)
        {
            e.items += 1;
        }
    }

    /// The seat's watcher saw this package's turn running: its silence clock starts again here. A
    /// session the seat did not open has no entry, and nothing is stamped for it.
    pub fn turned(&self, session: &str) {
        if let Some(e) = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(session)
        {
            e.last_turn_ms = now_ms();
        }
    }

    /// Every package whose silence is past the alert and not yet told about, and each one's stall.
    /// Taking one marks it told, so the caller says it once: the alert is one per episode, not one
    /// per pass.
    pub fn take_stalls(&self) -> Vec<(String, Stall)> {
        let now = now_ms();
        let mut out = Vec::new();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        for (session, e) in g.iter_mut() {
            // The push is only worth reading once the turn clock has run out: nothing a later
            // reading could find resets a clock that has not reached its threshold yet.
            if now - e.last_turn_ms < PACKAGE_SILENCE_ALERT_MS {
                continue;
            }
            let push = e.worktree.as_deref().and_then(pushed_ms);
            let Some(stall) = stall_of(Some(e.last_turn_ms), push, now) else {
                continue;
            };
            if e.told_about == Some(stall.due_ms) {
                continue;
            }
            e.told_about = Some(stall.due_ms);
            out.push((session.clone(), stall));
        }
        out
    }

    /// The packages this seat opened, by id. The seat forgot them when this process restarted -
    /// the ledger is process-owned - so a package started by an earlier bridge is warned about by
    /// nobody but the reaper.
    pub fn sessions(&self) -> Vec<String> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// Every package of this seat's whose hard bound is inside the lead and not yet told about,
    /// judged on the owner rows the caller read from the store. Taking one writes its instant down,
    /// so the alert is one per episode and not one per pass: the same `closes_at` is the same news,
    /// and only a reopen - which re-stamps `live_since_ms` - makes the next one worth saying.
    pub fn take_closing_soon(&self, rows: &[OwnerRow], now: i64) -> Vec<(String, ClosingSoon)> {
        let mut out = Vec::new();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        for o in rows {
            let Some(e) = g.get_mut(&o.id) else {
                // Not this seat's package: nobody here is owed a word about it.
                continue;
            };
            let Some(soon) = closing_soon(o.live_since(), o.hard_ttl_ms, o.standing, now) else {
                continue;
            };
            if e.told_close == Some(soon.closes_at) {
                continue;
            }
            e.told_close = Some(soon.closes_at);
            out.push((o.id.clone(), soon));
        }
        out
    }

    /// The stamps for one package, for a test and for a status line.
    pub fn peek(&self, session: &str) -> Option<LedgerEntry> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let e = g.get(session)?;
        Some(LedgerEntry {
            items: e.items,
            first_item_ms: e.first_item_ms,
            last_turn_ms: e.last_turn_ms,
            told_about: e.told_about,
        })
    }
}

/// [`Entry`] as a caller reads it: the same stamps, without the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerEntry {
    pub items: usize,
    pub first_item_ms: i64,
    pub last_turn_ms: i64,
    pub told_about: Option<i64>,
}

/// When this branch last moved on `origin`, as this repository's own ref file says: the moment of
/// the last push it made or fetched.
///
/// `None` means this checkout cannot tell - a branch never pushed, a tree not a worktree of a
/// repository, a `HEAD` that names no branch, a ref packed away rather than loose. It is never read
/// as *never pushed*, and the alert's words say what is known and not more.
pub fn pushed_ms(worktree: &Path) -> Option<i64> {
    let git = git_dir(worktree)?;
    let branch = branch_of_head(&git)?;
    let common = common_dir(&git);
    let ref_file = common
        .join("refs")
        .join("remotes")
        .join("origin")
        .join(branch);
    let ms = std::fs::metadata(ref_file)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis() as i64;
    (ms > 0).then_some(ms)
}

/// The git directory a worktree's `.git` names. A linked worktree's is a file pointing at its own
/// directory under the repository's `.git/worktrees/`; a plain checkout's is the directory.
fn git_dir(worktree: &Path) -> Option<PathBuf> {
    let git = worktree.join(".git");
    if git.is_dir() {
        return Some(git);
    }
    let text = std::fs::read_to_string(git).ok()?;
    let raw = text.trim().strip_prefix("gitdir:")?.trim();
    (!raw.is_empty()).then(|| PathBuf::from(raw))
}

/// The branch `HEAD` is on. `None` for a detached `HEAD`, which names no branch to look for.
fn branch_of_head(git: &Path) -> Option<String> {
    let text = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let branch = text.trim().strip_prefix("ref: refs/heads/")?.trim();
    (!branch.is_empty()).then(|| branch.to_string())
}

/// Where the refs live for a worktree's git directory: the common directory, which a linked
/// worktree names in its `commondir` file as a path relative to its own.
fn common_dir(git: &Path) -> PathBuf {
    let text = match std::fs::read_to_string(git.join("commondir")) {
        Ok(text) => text,
        Err(_) => return git.to_path_buf(),
    };
    let raw = text.trim();
    if raw.is_empty() {
        return git.to_path_buf();
    }
    let common = Path::new(raw);
    if common.is_absolute() {
        common.to_path_buf()
    } else {
        git.join(common)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const HOUR: i64 = 60 * 60 * 1000;

    /// A directory of its own, removed when the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let p = letibot_sessionlog::testing::scratch_root()
                .join(format!("package-age-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Scratch(p)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A repository with a commit on `main`, an `origin` beside it, and one worktree on `pk/x`.
    /// Whether that branch is pushed is what the caller decides, so the push is a method and not
    /// part of the fixture.
    struct Repo {
        /// Kept for the directory it cleans up, which is why it is named with an underscore.
        _scratch: Scratch,
        worktree: PathBuf,
    }

    impl Repo {
        fn new(tag: &str) -> Repo {
            let scratch = Scratch::new(tag);
            let git = |dir: &Path, args: &[&str]| {
                // The shared fixture git: none of the box's config, and an identity of its own, so
                // a global `commit.gpgsign` cannot make this fixture answer for the machine.
                let out = letibot_testenv::git_in(dir)
                    .args(args)
                    .output()
                    .expect("git");
                assert!(
                    out.status.success(),
                    "`git {}` said: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&out.stderr)
                );
            };
            let origin = scratch.0.join("origin.git");
            std::fs::create_dir_all(&origin).unwrap();
            git(&origin, &["init", "-q", "--bare", "."]);
            let main = scratch.0.join("repo");
            std::fs::create_dir_all(&main).unwrap();
            git(&main, &["init", "-q", "-b", "main", "."]);
            git(&main, &["commit", "-q", "--allow-empty", "-m", "x"]);
            git(
                &main,
                &["remote", "add", "origin", origin.to_str().unwrap()],
            );
            let worktree = scratch.0.join("wt");
            git(
                &main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "pk/x",
                    worktree.to_str().unwrap(),
                ],
            );
            Repo {
                _scratch: scratch,
                worktree,
            }
        }

        /// The branch this worktree stands on, pushed to `origin`.
        fn push(&self) {
            let out = letibot_testenv::git_in(&self.worktree)
                .args(["push", "-q", "origin", "pk/x"])
                .output()
                .expect("git push");
            assert!(
                out.status.success(),
                "the push said: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    /// The brief is the first item, so the third prompt is the last one the package takes.
    #[test]
    fn a_started_package_carries_its_brief_as_the_first_item() {
        let ledger = Ledger::new();
        ledger.opened("s-1", None);
        let seen = ledger.peek("s-1").expect("the brief was recorded");
        assert_eq!(seen.items, 1);
        assert_eq!(seen.first_item_ms, seen.last_turn_ms, "the brief turned it");
        assert_eq!(ledger.refuses_item("s-1"), None);
        ledger.took_item("s-1");
        assert_eq!(
            ledger.refuses_item("s-1"),
            None,
            "two carried, one more fits"
        );
        ledger.took_item("s-1");
        assert_eq!(
            ledger.peek("s-1").map(|e| e.items),
            Some(3),
            "the third item is the cap, not a refusal"
        );
        assert!(ledger.refuses_item("s-1").is_some(), "a fourth is refused");
    }

    /// The window is the package's own, measured from the brief this seat wrote down.
    #[test]
    fn a_package_past_its_window_is_refused_by_its_own_ledger() {
        let ledger = Ledger::new();
        ledger.opened("s-1", None);
        // Back-date the brief past the window rather than sleep through it.
        {
            let mut g = ledger.entries.lock().unwrap_or_else(|e| e.into_inner());
            let e = g.get_mut("s-1").unwrap();
            e.first_item_ms -= letibot_tools::lifecycle::PACKAGE_ITEM_WINDOW_MS + HOUR;
        }
        assert!(matches!(
            ledger.refuses_item("s-1"),
            Some(ItemRefusal::PastWindow { .. })
        ));
    }

    /// A session this bridge did not open is not its package: it is capped by nothing here, and no
    /// stall of its own is raised on the operator's head by a seat that merely watched it.
    #[test]
    fn a_session_this_bridge_did_not_open_is_not_in_the_ledger() {
        let ledger = Ledger::new();
        assert_eq!(ledger.refuses_item("s-9"), None);
        ledger.turned("s-9");
        ledger.took_item("s-9");
        assert_eq!(ledger.peek("s-9"), None, "nothing was invented for it");
        assert!(ledger.take_stalls().is_empty());
    }

    /// The alert's clock is the turn the seat saw, not the head it holds: a package whose turn the
    /// watcher keeps seeing is working, and one it stopped seeing is the one to tell about.
    #[test]
    fn a_turn_stamps_the_silence_clock_and_a_stall_needs_the_clock_to_run_out() {
        let ledger = Ledger::new();
        ledger.opened("s-1", None);
        assert!(ledger.take_stalls().is_empty(), "it has just been opened");
        ledger.turned("s-1");
        assert!(ledger.take_stalls().is_empty());
    }

    /// One alert per episode: the same silence read twice is the same `due_ms`, and the second
    /// reading says nothing. A turn after the alert arms the next episode - and the next episode is a
    /// NEW instant, which is the only thing that makes it a new one.
    #[test]
    fn a_stall_is_told_about_once_and_a_fresh_turn_arms_the_next_one() {
        let ledger = Ledger::new();
        ledger.opened("s-1", None);
        // The brief's turn is three hours and a minute old, and nothing has been pushed.
        {
            let mut g = ledger.entries.lock().unwrap_or_else(|e| e.into_inner());
            g.get_mut("s-1").unwrap().last_turn_ms -= PACKAGE_SILENCE_ALERT_MS + 60_000;
        }
        let first = ledger.take_stalls();
        assert_eq!(first.len(), 1, "the silence is due");
        let (session, stall) = &first[0];
        assert_eq!(session, "s-1");
        assert!(stall.silent_ms() >= PACKAGE_SILENCE_ALERT_MS);
        assert_eq!(
            ledger.peek("s-1").and_then(|e| e.told_about),
            Some(stall.due_ms),
            "the episode is written down as told"
        );
        assert!(
            ledger.take_stalls().is_empty(),
            "the same episode is not said twice"
        );
        // A turn lands: the clock runs again, and the NEXT silence is a different episode. Back-dated
        // by a different amount on purpose - the once-key IS the instant the silence became due, so a
        // second episode that became due at the SAME instant would be, correctly, the same one.
        ledger.turned("s-1");
        {
            let mut g = ledger.entries.lock().unwrap_or_else(|e| e.into_inner());
            g.get_mut("s-1").unwrap().last_turn_ms -= PACKAGE_SILENCE_ALERT_MS + 5 * 60_000;
        }
        let again = ledger.take_stalls();
        assert_eq!(again.len(), 1, "a new episode is a new alert");
        assert_ne!(again[0].1.due_ms, stall.due_ms);
    }

    /// The push stamp is the repository's own record of the branch moving on `origin`, read out of
    /// a linked worktree through its git directory - no `git` call, and no guess.
    #[test]
    fn a_push_is_read_from_the_branchs_own_ref_on_origin() {
        let repo = Repo::new("pushed");
        assert_eq!(
            pushed_ms(&repo.worktree),
            None,
            "a branch that has never been pushed has nothing to read"
        );
        repo.push();
        let at = pushed_ms(&repo.worktree).expect("the push moved the origin ref");
        let now = now_ms();
        assert!(
            at <= now && now - at < 5 * 60 * 1000,
            "the ref's own mtime is the push: {at} against {now}"
        );
    }

    /// A push resets the silence clock: a package that has taken no turn for six hours but put its
    /// work on `origin` a moment ago has delivered something, and is not the one to wake the operator
    /// for. The push is read off the branch's own ref, in the ledger's own pass. (The other half -
    /// both stamps past the threshold - is `stall_of`'s own test, where the instants can be named.)
    #[test]
    fn a_recent_push_keeps_a_package_that_takes_no_turn_off_the_alert() {
        let repo = Repo::new("push-saves-it");
        repo.push();
        let ledger = Ledger::new();
        ledger.opened("s-1", Some(repo.worktree.clone()));
        {
            let mut g = ledger.entries.lock().unwrap_or_else(|e| e.into_inner());
            g.get_mut("s-1").unwrap().last_turn_ms -= PACKAGE_SILENCE_ALERT_MS * 2;
        }
        assert!(
            ledger.take_stalls().is_empty(),
            "the push is the work arriving"
        );
        // The same silence with no tree to read the push from IS due: the turn alone carries it, and
        // the alert says *no push this side can read* rather than claiming nothing was pushed.
        let blind = Ledger::new();
        blind.opened("s-1", None);
        {
            let mut g = blind.entries.lock().unwrap_or_else(|e| e.into_inner());
            g.get_mut("s-1").unwrap().last_turn_ms -= PACKAGE_SILENCE_ALERT_MS * 2;
        }
        let due = blind.take_stalls();
        assert_eq!(
            due.len(),
            1,
            "a turn past the threshold carries the alert alone"
        );
        assert_eq!(due[0].1.last_push_ms, None);
        assert!(
            due[0].1.words().contains("no push this side can read"),
            "{}",
            due[0].1.words()
        );
    }

    /// A tree that is not a repository at all answers `None`, which the alert reads as *this seat
    /// cannot tell* and never as *nothing was pushed*.
    #[test]
    fn a_tree_that_is_no_repository_has_no_push_to_read() {
        let scratch = Scratch::new("not-a-repo");
        assert_eq!(pushed_ms(&scratch.0), None);
    }

    /// A package an hour from its hard bound is told about ONCE, not once a sweep: the same
    /// `closes_at` is the same news. A reopen re-stamps `live_since_ms`, and the next instant is
    /// worth saying again - which is why the key is the instant and not a flag.
    #[test]
    fn a_package_at_its_hard_bound_is_told_about_once() {
        let day = 24 * 60 * 60 * 1000;
        let opened = 10 * day;
        let l = Ledger::new();
        l.opened("s-1", None);
        let mut row = letibot_tokencore::store::OwnerRow::live(
            "s-1",
            letibot_tokencore::store::OwnerKind::Package,
            None,
            opened,
        );
        row.hard_ttl_ms = Some(day);
        // Two hours off: not news yet.
        assert!(
            l.take_closing_soon(&[row.clone()], opened + day - 2 * HOUR)
                .is_empty(),
            "a package two hours from its bound was already warned"
        );
        // Inside the lead: the word goes out.
        let told = l.take_closing_soon(&[row.clone()], opened + day - HOUR);
        assert_eq!(told.len(), 1, "an hour from its bound and nothing said");
        assert_eq!(told[0].0, "s-1");
        assert_eq!(told[0].1.closes_at, opened + day);
        assert_eq!(told[0].1.in_ms, HOUR);
        // The next pass, a minute on: the same instant is the same news.
        assert!(
            l.take_closing_soon(&[row.clone()], opened + day - HOUR + 60_000)
                .is_empty(),
            "the same bound was announced twice"
        );
        // A reopen moves the instant, and the new one is news again.
        row.live_since_ms = Some(opened + day);
        let again = l.take_closing_soon(&[row], opened + 2 * day - 60_000);
        assert_eq!(again.len(), 1, "a reopened package's new bound went unsaid");
        assert_eq!(again[0].1.closes_at, opened + 2 * day);
    }

    /// The exemption reads through the ledger, and so does ownership: a standing owner has no bound
    /// to be warned about, and a row whose package this seat never opened is not this seat's word.
    #[test]
    fn a_standing_package_and_a_stranger_are_not_warned_about() {
        let day = 24 * 60 * 60 * 1000;
        let opened = 10 * day;
        let at = opened + day - 60_000;
        let l = Ledger::new();
        l.opened("s-1", None);
        let mut standing = letibot_tokencore::store::OwnerRow::live(
            "s-1",
            letibot_tokencore::store::OwnerKind::Package,
            None,
            opened,
        );
        standing.hard_ttl_ms = Some(day);
        standing.standing = true;
        assert!(
            l.take_closing_soon(&[standing], at).is_empty(),
            "a standing package was told a bound it does not have"
        );
        // The same row, a seat that never opened the package: it has no word to say about it.
        let other = Ledger::new();
        let mut row = letibot_tokencore::store::OwnerRow::live(
            "s-1",
            letibot_tokencore::store::OwnerKind::Package,
            None,
            opened,
        );
        row.hard_ttl_ms = Some(day);
        assert!(other.take_closing_soon(&[row], at).is_empty());
    }
}
