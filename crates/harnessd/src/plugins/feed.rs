//! The feeds a pane is handed, built where the data lives. A pane never runs anything for
//! its data: it declares which of the host's own facts it reads (`feeds = ["sessions"]`)
//! and is handed exactly those.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use letibot_sessionlog::registry::Registry;
// The host's clock, in unix millis. See this module's note: a guest has none.
pub(crate) use letibot_metrics::now_ms;
use serde_json::{Value, json};

/// Where a pane's session list comes from. One implementation in the daemon (the registry); a test
/// stands in its own, which is what makes a pane's feed testable without a daemon.
pub trait SessionFeed: Send + Sync {
    /// Every session this host knows, live and on disk, as the `sessions` feed spells one.
    fn rows(&self) -> Vec<Value>;
}

/// The daemon's own list: the registry's briefs - which already join the live sessions with the
/// store's rows - plus the repository each workspace is in.
pub struct RegistryFeed {
    registry: Arc<Registry>,
    /// The repository of each workspace, asked of git once: a `rev-parse` per session per frame
    /// would be a process per row every five seconds, and a workspace's repository does not change
    /// while a daemon runs. A workspace git cannot answer for is cached as empty too.
    repos: Mutex<HashMap<PathBuf, String>>,
    /// The last rows and when they were built: every pane frame asks, and each build walks the
    /// store's sessions.
    rows: Mutex<Option<(std::time::Instant, Vec<Value>)>>,
}

/// How long a built `sessions` feed is reused. The panes redraw every few seconds; a row older
/// than this is the most a pane can show stale.
const ROWS_TTL: std::time::Duration = std::time::Duration::from_secs(2);

impl RegistryFeed {
    pub fn new(registry: Arc<Registry>) -> RegistryFeed {
        RegistryFeed {
            registry,
            repos: Mutex::new(HashMap::new()),
            rows: Mutex::new(None),
        }
    }

    /// The repository `workspace` is in, or `""` when it is in none (or git could not say).
    fn repo(&self, workspace: &str) -> String {
        if workspace.trim().is_empty() {
            return String::new();
        }
        let path = PathBuf::from(workspace);
        if let Ok(cache) = self.repos.lock()
            && let Some(found) = cache.get(&path)
        {
            return found.clone();
        }
        let found = repository_of(&path);
        if let Ok(mut cache) = self.repos.lock() {
            cache.insert(path, found.clone());
        }
        found
    }
}

impl SessionFeed for RegistryFeed {
    fn rows(&self) -> Vec<Value> {
        if let Some((at, rows)) = &*self.rows.lock().unwrap_or_else(|e| e.into_inner())
            && at.elapsed() < ROWS_TTL
        {
            return rows.clone();
        }
        let built = self.build_rows();
        *self.rows.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((std::time::Instant::now(), built.clone()));
        built
    }
}

impl RegistryFeed {
    fn build_rows(&self) -> Vec<Value> {
        let briefs = letibot_plugin::pane::cap_session_rows(self.registry.list(), |b| {
            (b.live || b.status.running || b.status.heads > 0, b.moved_ms)
        });
        briefs
            .into_iter()
            .map(|b| {
                let workspace = b.wiring.workspace.clone();
                let repo = self.repo(&workspace);
                json!({
                    "id": b.session_id,
                    "title": b.title,
                    "slug": b.slug,
                    "parent": b.parent_session_id,
                    // The origin's wire word - the same one the store holds.
                    "origin": b.origin.as_str(),
                    "live": b.live,
                    "running": b.status.running,
                    "heads": b.status.heads,
                    "items": b.status.items,
                    "stored": b.stored_items,
                    "model": b.wiring.model,
                    "workspace": workspace,
                    "waits_on": b.pending.len().max(b.waits_on_operator),
                    "pending": b.pending,
                    "nags_paused": b.nags_paused.is_some(),
                    "moved_ms": b.moved_ms,
                    "repo": repo,
                })
            })
            .collect()
    }
}

/// The `sessions` feed as a pane is handed it: the rows, the session the pane belongs to (which is
/// what `here` means to a pane the daemon draws), the host's home and the host's clock.
pub fn sessions(source: &dyn SessionFeed, here: &str) -> Value {
    json!({
        "sessions": source.rows(),
        "here": here,
        "home": home(),
        "now": now_ms(),
    })
}

/// Where a pane's `github` feed comes from: the daemon's own reviewer seat, which is
/// `crate::github::Github`. A trait so a test's host is handed a seat without a daemon.
pub trait GithubFeed: Send + Sync {
    /// The seat's snapshot as its pane reads it, or `None` when nobody attached a scope: a pane
    /// handed no key says *no scope is attached*, which is not an empty scope.
    fn github(&self) -> Option<Value>;
}

/// The registry's GitHub seat, as a host's feed: the daemon installs one seat on its registry, and
/// every session's host is handed this adapter rather than a second copy of the seat.
pub struct SeatFeed(pub Arc<dyn letibot_sessionlog::registry::GithubSeat>);

impl GithubFeed for SeatFeed {
    fn github(&self) -> Option<Value> {
        self.0.feed()
    }
}

/// The host's home, so a layer can draw `~/…` - the same shortening the head's own list does.
fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// The checkout a session's tree belongs to: [`repository_of`]'s folder, or the tree itself when it
/// is in no repository. A pane's relative `read` resolves here first (see `look::Trees`).
pub(crate) fn checkout_of(workspace: &Path) -> PathBuf {
    let named = repository_of(workspace);
    if named.is_empty() {
        workspace.to_path_buf()
    } else {
        PathBuf::from(named)
    }
}

/// The folder of `workspace`'s git common directory - the checkout a worktree was cut from, which is
/// what a person means by *this project*. `--git-common-dir`, not `--show-toplevel`, because inside
/// a worktree the top level IS the worktree; absolute, because a plain repo answers `.git`.
pub(crate) fn repository_of(workspace: &Path) -> String {
    if !workspace.is_dir() {
        return String::new();
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        // A repository with no network access must fail rather than prompt: the daemon is not a
        // terminal, and a git waiting on a username is a pane that never answers.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output();
    let Ok(out) = out else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    let common = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if common.is_empty() {
        return String::new();
    }
    let common = PathBuf::from(common);
    match common.file_name().and_then(|n| n.to_str()) {
        Some(".git") => common
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        // A bare repository, or a layout whose common dir is not called `.git`: the directory
        // itself is the closest honest answer.
        _ => common.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A feed says `0` and `""` rather than guessing: the two facts only the host can answer, and
    /// the two a plugin must draw as *not told* rather than as *now* and *its own folder*.
    #[test]
    fn a_workspace_outside_a_repository_is_an_empty_answer() {
        assert_eq!(repository_of(Path::new("/definitely/not/here")), "");
        let dir = letibot_testenv::temp_dir().join(format!("letibot-feed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        assert_eq!(
            repository_of(&dir),
            "",
            "a plain directory is in no repository, and an empty answer says so"
        );
        let _ = std::fs::remove_dir(&dir);
    }

    /// A worktree's repository is the checkout it was cut from, not the worktree - the whole reason
    /// `--git-common-dir` is asked instead of `--show-toplevel`.
    #[test]
    fn a_worktrees_repository_is_the_checkout_not_the_worktree() {
        let root =
            letibot_testenv::temp_dir().join(format!("letibot-feed-git-{}", std::process::id()));
        let repo = root.join("proj");
        let tree = root.join("proj").join("worktrees").join("agent-x");
        std::fs::create_dir_all(&tree).expect("the tree");
        let git = |args: &[&str]| {
            letibot_tools::testing::git(&repo)
                .args(args)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !git(&["init", "-q"]) {
            let _ = std::fs::remove_dir_all(&root);
            return letibot_tokencore::apparatus::absent("`git`");
        }
        letibot_tools::testing::repo_config(&repo);
        let made = git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "agent-x",
            tree.to_str().unwrap(),
        ]);
        assert!(made, "the worktree");
        // git answers a resolved path, and on some boxes `/var` is a symlink to `/private/var` - so
        // the expectation is canonicalised rather than compared against the spelling this test made
        // the directory with.
        let want = std::fs::canonicalize(&repo)
            .expect("the checkout")
            .display()
            .to_string();
        assert_eq!(
            repository_of(&tree),
            want,
            "a worktree's repository is the checkout"
        );
        assert_eq!(repository_of(&repo), want, "and the checkout's is itself");
        let _ = std::fs::remove_dir_all(&root);
    }
}
