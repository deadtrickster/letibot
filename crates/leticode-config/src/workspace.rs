//! Whether a folder that is not itself in a git repository may take a child repository as its
//! project. The head and the daemon both ask here, so they cannot disagree.

use std::path::{Path, PathBuf};

use crate::LeticodeConfig;

/// Check a `[project]` table: the only key is `repository`, a boolean. The error names the line.
pub(crate) fn validate(
    table: Option<&toml::Value>,
    path: &Path,
    text: &str,
    user: bool,
) -> Result<(), String> {
    let Some(v) = table else { return Ok(()) };
    let Some(t) = v.as_table() else {
        return Err(format!(
            "{}:{}: [project] is a table; the key is `repository`",
            path.display(),
            crate::line_of(text, "project")
        ));
    };
    for (key, v) in t {
        let from = crate::at(path, text, key, user);
        match (key.as_str(), v.as_bool()) {
            ("repository", Some(_)) => {}
            ("repository", None) => {
                return Err(format!("{from}: [project] repository is true or false"));
            }
            _ => {
                return Err(format!(
                    "{from}: [project] has no key `{key}`; it is `repository`"
                ));
            }
        }
    }
    Ok(())
}

/// The home directory, from `$HOME`. `None` when unset.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// `[project] repository` of one file: `Some(false)` only when it says so, `Some(true)` when it
/// says true. An unreadable or malformed file says nothing; the config loader reports it.
fn repository_key(path: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    value.get("project")?.get("repository")?.as_bool()
}

/// May `dir` adopt a repository among its children (a single one, or a folder of same-owner
/// repositories)? Never for `home`: a home directory holds dotfile checkouts, not a project.
/// Otherwise yes, unless `[project] repository = false` in the nearest `leticode.toml` at or above
/// `dir`, else in `user_file`.
pub fn adopts_children_in(dir: &Path, home: Option<&Path>, user_file: &Path) -> bool {
    if home.is_some_and(|h| same_dir(dir, h)) {
        return false;
    }
    let project = LeticodeConfig::discover(dir).and_then(|p| repository_key(&p));
    project
        .or_else(|| repository_key(user_file))
        .unwrap_or(true)
}

/// [`adopts_children_in`] with the real home and the real user file.
pub fn adopts_children(dir: &Path) -> bool {
    adopts_children_in(dir, home_dir().as_deref(), &crate::user_path())
}

/// The main checkout of the repository `dir` is in, or holds as a project's: the child named like
/// the folder (`~/Projects/letibot/letibot`), else its only child that is a checkout - worktrees of
/// one repository counting as one, by their common directory. `None` when `dir` is in none and
/// holds none or several, which is a project whose seats are identified with nobody.
///
/// Read from git's own FILES and not from a process: a seat asks this once per tick, and a
/// `git rev-parse` per ask is the daemon's idle load.
pub fn repository_of(dir: &Path) -> Option<PathBuf> {
    repository_of_in(dir, home_dir().as_deref(), &crate::user_path())
}

/// [`repository_of`] with the home and the user's file named, which is what a test supplies.
pub fn repository_of_in(dir: &Path, home: Option<&Path>, user_file: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    if let Some(one) = dir.ancestors().find_map(checkout_at) {
        return Some(one);
    }
    match repositories_under_in(dir, home, user_file).as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// The repositories a folder holds as a PROJECT's: the child named like it
/// (`~/Projects/letibot/letibot`), else every child that is a checkout, each named by the main
/// checkout it belongs to - so two worktrees of one repository are one entry and not two. Empty
/// when the folder may not adopt a child ([`adopts_children`]), or holds none.
pub fn repositories_under(dir: &Path) -> Vec<PathBuf> {
    repositories_under_in(dir, home_dir().as_deref(), &crate::user_path())
}

/// [`repositories_under`] with the home and the user's file named.
pub fn repositories_under_in(dir: &Path, home: Option<&Path>, user_file: &Path) -> Vec<PathBuf> {
    if !dir.is_dir() || !adopts_children_in(dir, home, user_file) {
        return Vec::new();
    }
    if let Some(name) = dir.file_name()
        && let Some(named) = checkout_at(&dir.join(name))
    {
        return vec![named];
    }
    let mut found: Vec<PathBuf> = dir
        .read_dir()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| checkout_at(&e.path()))
        .collect();
    found.sort();
    found.dedup();
    found
}

/// The main checkout of the repository `dir` ITSELF is: a `.git` directory is the checkout, and a
/// `.git` FILE is a linked worktree, whose `commondir` names the checkout it was cut from.
fn checkout_at(dir: &Path) -> Option<PathBuf> {
    let dot = dir.join(".git");
    if dot.is_dir() {
        return Some(std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let gitdir = dir.join(text.trim().strip_prefix("gitdir:")?.trim());
    let common = std::fs::read_to_string(gitdir.join("commondir"))
        .ok()
        .map(|c| gitdir.join(c.trim()))?;
    let common = std::fs::canonicalize(&common).unwrap_or(common);
    Some(match common.file_name() {
        Some(n) if n == ".git" => common.parent().map(Path::to_path_buf).unwrap_or(common),
        _ => common,
    })
}

/// What a header shows where a repository would be, when the folder is home.
pub fn is_home(dir: &Path) -> bool {
    home_dir().is_some_and(|h| same_dir(dir, &h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-ws-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// R396: a folder that is not a checkout is the repository it holds - the child named like it,
    /// else its only one, with two worktrees of a repository counting as that one.
    #[test]
    fn a_parent_is_the_repository_it_holds() {
        let parent = tmp("parent");
        let none = parent.join("no-leticode.toml");
        let repo = parent.join("letibot");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let want = std::fs::canonicalize(&repo).unwrap();
        assert_eq!(
            repository_of_in(&parent, None, &none),
            Some(want.clone()),
            "the only child that is a checkout"
        );
        // Two worktrees of it, cut beside the checkout: still one repository. A worktree's `.git` is a
        // FILE that names its gitdir - not a directory, which is the checkout's own shape.
        for wt in ["wt-a", "wt-b"] {
            let dir = parent.join(wt);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(".git"),
                format!(
                    "gitdir: {}\n",
                    repo.join(".git/worktrees").join(wt).display()
                ),
            )
            .unwrap();
            std::fs::create_dir_all(repo.join(".git/worktrees").join(wt)).unwrap();
            std::fs::write(
                repo.join(".git/worktrees").join(wt).join("commondir"),
                "../..\n",
            )
            .unwrap();
        }
        assert_eq!(
            repository_of_in(&parent, None, &none),
            Some(want),
            "worktrees of one repository are one repository, by their common directory"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    /// The child named like the folder wins over the others, which is the operator's layout:
    /// `~/Projects/letibot/letibot`. So the PARENT is a folder called `letibot` - `tmp` prefixes
    /// its own name, and a parent called `lc-ws-letibot-<pid>` has no child of that name.
    #[test]
    fn the_child_named_like_the_folder_is_the_project() {
        let outer = tmp("named");
        let parent = outer.join("letibot");
        std::fs::create_dir_all(&parent).unwrap();
        let none = parent.join("no-leticode.toml");
        for name in ["letibot", "other"] {
            std::fs::create_dir_all(parent.join(name).join(".git")).unwrap();
        }
        assert_eq!(
            repository_of_in(&parent, None, &none),
            Some(std::fs::canonicalize(parent.join("letibot")).unwrap())
        );
        let _ = std::fs::remove_dir_all(&outer);
    }

    /// Two repositories under one parent are no project, and so are none at all.
    #[test]
    fn two_repositories_under_one_parent_are_none() {
        let parent = tmp("two");
        let none = parent.join("no-leticode.toml");
        assert_eq!(
            repository_of_in(&parent, None, &none),
            None,
            "an empty folder"
        );
        for name in ["alpha", "beta"] {
            std::fs::create_dir_all(parent.join(name).join(".git")).unwrap();
        }
        assert_eq!(repository_of_in(&parent, None, &none), None);
        assert_eq!(repositories_under_in(&parent, None, &none).len(), 2);
        let _ = std::fs::remove_dir_all(&parent);
    }

    /// A folder inside a checkout, and a worktree of it, are that checkout's main one.
    #[test]
    fn a_folder_in_a_checkout_is_that_checkout() {
        let parent = tmp("inside");
        let none = parent.join("no-leticode.toml");
        let repo = parent.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let sub = repo.join("crates");
        std::fs::create_dir_all(&sub).unwrap();
        let want = Some(std::fs::canonicalize(&repo).unwrap());
        assert_eq!(repository_of_in(&repo, None, &none), want);
        assert_eq!(repository_of_in(&sub, None, &none), want);
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn home_never_adopts_and_others_do() {
        let home = tmp("home");
        let other = tmp("other");
        let none = home.join("none.toml");
        assert!(!adopts_children_in(&home, Some(&home), &none));
        assert!(adopts_children_in(&other, Some(&home), &none));
    }

    /// **A home holding ONE checkout is still no project.** The single-child arm would otherwise take
    /// it (MEASURED: a fixture's "home" held a repository and a worktree of it, R396 folded the
    /// worktree into the repository, and the home session was identified with it).
    #[test]
    fn a_home_holding_one_checkout_adopts_no_repository() {
        let home = tmp("home-one");
        let none = home.join("none.toml");
        let repo = home.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(
            repository_of_in(&home, Some(&home), &none),
            None,
            "a user's home is never the project of a checkout it happens to hold"
        );
        // And the same folder, when it is nobody's home, is that repository's project.
        assert_eq!(
            repository_of_in(&home, None, &none),
            Some(std::fs::canonicalize(&repo).unwrap())
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn project_key_turns_it_off() {
        let dir = tmp("key");
        std::fs::write(dir.join("leticode.toml"), "[project]\nrepository = false\n").unwrap();
        assert!(!adopts_children_in(&dir, None, &dir.join("none.toml")));
        let user = tmp("key-user").join("u.toml");
        std::fs::write(&user, "[project]\nrepository = false\n").unwrap();
        let plain = tmp("key-plain");
        assert!(!adopts_children_in(&plain, None, &user));
    }
}
