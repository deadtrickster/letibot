//! This box's peering, as the coordinator's owner sets it up: is there a cookie, is peering
//! switched on, where does a project's repository live, and what are this box's seats on.
//!
//! The room crate links the boxes and knows nothing of git or of a config file, and this is the
//! half that does. Nothing here runs unless the operator wrote `~/.config/letibot/cookie`: a box
//! with no cookie is a box whose coordinator is exactly what it was before peering existed.

use std::path::Path;
use std::time::Duration;

use letibot_room::Server;
use letibot_room::peer::cookie;
use letibot_room::peer::{Cookie, Peer, PeerConfig, ProjectProfile, RepoIdentity, SeatProfile};

/// How often this box re-reads what its seats are on and what its projects are. A seat's task line
/// changes when it says so, and the peer sends a list only when it differs, so this is a poll and
/// not a line per edit.
pub const REFRESH: Duration = Duration::from_secs(10);

/// Where the cookie lives: `~/.config/letibot/cookie`, beside the file that names the model.
pub fn cookie_path() -> std::path::PathBuf {
    cookie::path_in(
        &letibot_provider::keys::config_file()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| Path::new(".").to_path_buf()),
    )
}

/// Open this box's peering and give it to `server`, or say why this box does not peer and answer
/// `None` - which is the ordinary case and not an error.
///
/// The refusal is by name and goes to the log: a cookie at a mode anybody could read is the one
/// thing here that must not be silent, because the operator believes the box is private.
pub fn start(server: &Server) -> Option<Peer> {
    let user = match crate::leticode_config::load_user() {
        Ok(config) => config,
        Err(why) => {
            eprintln!("harnessd: leticode.toml: {why} - this box does not peer");
            return None;
        }
    };
    if !user.peering.peers() {
        eprintln!("harnessd: [peering] enabled = false - this box does not peer");
        return None;
    }
    let path = cookie_path();
    let cookie = match Cookie::load(&path) {
        Ok(cookie) => cookie,
        Err(cookie::CookieError::Absent) => return None,
        Err(why) => {
            eprintln!("harnessd: {why}");
            return None;
        }
    };
    let mut config = PeerConfig::new(server.seat_host(), cookie);
    if let Some(port) = user.peering.port {
        config = config.with_port(port);
    }
    if let Some(port) = user.peering.group_port {
        let group = user
            .peering
            .group
            .as_deref()
            .and_then(|g| g.parse().ok())
            .unwrap_or(config.group);
        config = config.at_group(group, port);
    }
    let (peer, events) = match Peer::open(config) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!(
                "harnessd: this box could not open a link listener for peering ({e}) - it does not \
                 peer, and its own room is unaffected"
            );
            return None;
        }
    };
    server.with_peer(peer.clone(), events);
    publish(server, &peer);
    eprintln!(
        "harnessd: peering as {} on port {} - a box with this LAN's cookie may link to it",
        peer.host(),
        peer.port()
    );
    let writing = peer.clone();
    let serving = server.clone();
    std::thread::spawn(move || {
        // The coordinator's stop takes the peer out of the server, and that is the end of this.
        while serving.peer().is_some() {
            std::thread::sleep(REFRESH);
            publish(&serving, &writing);
        }
    });
    Some(peer)
}

/// Say what this box's seats are on, and what its projects are: one call, so a seat cannot be
/// published against a project list that is a poll older.
pub fn publish(server: &Server, peer: &Peer) {
    let projects: Vec<ProjectProfile> = server
        .projects()
        .into_iter()
        .filter(|key| !key.is_empty())
        .map(|key| {
            let root = server.project_root(&key);
            let identity = identity_of(Path::new(&root));
            if identity.is_none()
                && let Some(note) = several_note(Path::new(&root))
            {
                eprintln!("{note}");
            }
            ProjectProfile {
                identity: identity.unwrap_or_default(),
                introduce: introduce_here(Path::new(&root)),
                key,
            }
        })
        .collect();
    let seats: Vec<SeatProfile> = server
        .seat_rows()
        .into_iter()
        .map(|row| {
            let identity = projects
                .iter()
                .find(|p| p.key == row.project)
                .map(|p| p.identity.clone())
                .unwrap_or_default();
            SeatProfile::new(row.id, &identity, &row.branch, &row.task).with_nick(&row.nick)
        })
        .collect();
    peer.publish_projects(projects);
    peer.publish(seats);
}

/// A repository by its identity: the first commit of its history and where its remote says it
/// lives - never the path, because the other box checked it out somewhere else.
///
/// The repository is the project ROOT's, which need not be a checkout: `~/Projects/letibot` holds
/// `letibot/` and the worktrees cut beside it, and its identity is that repository's (R396).
///
/// `None` when the folder is in no checkout and holds none or several, which is a project whose
/// seats are matched with nobody and introduced to nobody.
pub fn identity_of(root: &Path) -> Option<RepoIdentity> {
    if root.as_os_str().is_empty() || !root.is_dir() {
        return None;
    }
    let repo = crate::leticode_config::workspace::repository_of(root)?;
    let commit = git(&repo, &["rev-list", "--max-parents=0", "HEAD"])?;
    let remote = git(&repo, &["config", "--get", "remote.origin.url"]).unwrap_or_default();
    Some(RepoIdentity::of(&commit, &remote))
}

/// Why a project root has no identity, when the reason is that it holds SEVERAL repositories -
/// said once per root, because a seat that matches nobody is otherwise a silence.
///
/// `None` when there is nothing to say: one repository or none, or this root was already named.
pub fn several_note(root: &Path) -> Option<String> {
    let found = crate::leticode_config::workspace::repositories_under(root);
    if found.len() < 2 {
        return None;
    }
    static SAID: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.iter().any(|said| said == root) {
            return None;
        }
        said.push(root.to_path_buf());
    }
    let names: Vec<String> = found
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    Some(format!(
        "harnessd: {} holds {} repositories ({}) and this box peers on none of them, so its seats \
         are matched with nobody and introduced to nobody - a project is one repository, or a \
         folder whose children are one",
        root.display(),
        found.len(),
        names.join(", ")
    ))
}

/// Does this project's own `leticode.toml` opt out of introductions? A file that will not parse is
/// the project's own business and the session already says so: here it means *in*.
fn introduce_here(root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return true;
    }
    match crate::leticode_config::LeticodeConfig::discover(root) {
        Some(path) => crate::leticode_config::LeticodeConfig::load(&path)
            .map(|c| c.peering.introduces())
            .unwrap_or(true),
        None => true,
    }
}

/// One `git` question, answered on one line. A repository with no commits answers nothing for
/// `rev-list`, which is the `None` this returns rather than a fabricated identity.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_repository_is_known_by_its_first_commit_and_its_remote() {
        // The tree this test runs in is a checkout, so the real reader has something to read.
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let identity = identity_of(here).expect("this crate is in a git checkout");
        assert!(
            identity.as_str().starts_with("local@") || identity.as_str().contains('@'),
            "{identity:?}"
        );
        assert!(!identity.as_str().contains(here.to_str().unwrap_or("")));
        // A folder that is not a repository is nobody, and not a guess.
        let tmp = std::env::temp_dir().join(format!("lb-peer-id-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        assert_eq!(identity_of(&tmp), None);
        assert_eq!(identity_of(Path::new("")), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A scratch folder of this test's own, at the short root a socket path needs.
    fn scratch(name: &str) -> PathBuf {
        let dir = letibot_sessionlog::testing::scratch_root()
            .join(format!("lb-peer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        dir
    }

    fn run(at: &Path, args: &[&str]) {
        let out = letibot_tools::testing::git(at)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {} in {}: {}",
            args.join(" "),
            at.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository with one commit and a remote, so an identity can be read off it.
    fn a_repository(at: &Path, remote: &str) {
        std::fs::create_dir_all(at).expect("a folder for the repository");
        run(at, &["init", "-q", "-b", "main"]);
        letibot_tools::testing::repo_config(at);
        std::fs::write(at.join("README.md"), "the work\n").expect("a file to commit");
        run(at, &["add", "-A"]);
        run(at, &["commit", "-q", "-m", "the first commit"]);
        run(at, &["remote", "add", "origin", remote]);
    }

    /// A linked worktree of `repo` at `at`, on a branch of its own.
    fn a_worktree(repo: &Path, at: &Path, branch: &str) {
        run(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                at.to_str().expect("a utf-8 path"),
            ],
        );
    }

    /// R396, the operator's own layout: `~/Projects/letibot` is not a checkout and holds the
    /// repository beside the worktrees cut from it. The identity was empty there, so every seat
    /// published `(no branch)` and a Mac seat on the same repository matched nobody.
    #[test]
    fn a_parent_that_holds_one_repository_and_its_worktrees_is_that_repository() {
        let parent = scratch("parent-worktrees");
        let repo = parent.join("letibot");
        a_repository(&repo, "git@github.com:deadtrickster/letibot.git");
        for branch in ["wt-a", "wt-b"] {
            a_worktree(&repo, &parent.join(branch), branch);
        }
        let own = identity_of(&repo).expect("the checkout has an identity");
        assert_eq!(
            identity_of(&parent),
            Some(own.clone()),
            "the parent holds one repository - the worktrees are that repository, by their common \
             directory - so the project is identified as it"
        );
        assert_eq!(
            identity_of(&parent.join("wt-a")),
            Some(own),
            "and a worktree cut beside the checkout is the same repository"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    /// Two repositories under one parent are no project: the identity is nobody's, and not the
    /// first child's by luck.
    #[test]
    fn a_parent_holding_two_unrelated_repositories_has_no_identity() {
        let parent = scratch("parent-two");
        a_repository(&parent.join("alpha"), "git@github.com:dead/alpha.git");
        a_repository(&parent.join("beta"), "git@github.com:dead/beta.git");
        assert_eq!(
            identity_of(&parent),
            None,
            "which of the two is the project is not something a reader can know"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    /// Two repositories under one parent are said once, and the sentence names them - a seat that
    /// matches nobody is otherwise a silence.
    #[test]
    fn two_repositories_under_one_parent_are_said_once() {
        let parent = scratch("parent-note");
        a_repository(&parent.join("alpha"), "git@github.com:dead/alpha.git");
        a_repository(&parent.join("beta"), "git@github.com:dead/beta.git");
        let said = several_note(&parent).expect("the first publish says why");
        assert!(said.contains("alpha") && said.contains("beta"), "{said}");
        assert_eq!(several_note(&parent), None, "and the rest are silent");
        // A project that is one repository has nothing to be told about.
        let one = scratch("parent-quiet");
        a_repository(&one.join("only"), "git@github.com:dead/only.git");
        assert_eq!(several_note(&one), None);
        let _ = std::fs::remove_dir_all(&parent);
        let _ = std::fs::remove_dir_all(&one);
    }

    /// A root that is itself a checkout is unchanged: its own identity, and its subdirectories'
    /// too, because the checkout is what a folder inside it means.
    #[test]
    fn a_root_that_is_itself_a_checkout_is_unchanged() {
        let parent = scratch("checkout");
        let repo = parent.join("letibot");
        a_repository(&repo, "git@github.com:deadtrickster/letibot.git");
        std::fs::create_dir_all(repo.join("crates")).expect("a subdirectory");
        assert_eq!(
            identity_of(&parent.join("letibot")),
            Some(RepoIdentity::of(
                &git(&repo, &["rev-parse", "HEAD"]).expect("the checkout has a commit"),
                "git@github.com:deadtrickster/letibot.git",
            )),
            "its own first commit and remote, as before"
        );
        assert_eq!(
            identity_of(&repo.join("crates")),
            identity_of(&repo),
            "and a folder inside it is the checkout it is in"
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn the_cookie_is_the_one_beside_the_file_that_names_the_model() {
        let path = cookie_path();
        assert_eq!(path.file_name().unwrap(), "cookie");
        assert_eq!(
            path.parent(),
            letibot_provider::keys::config_file().parent()
        );
    }
}
