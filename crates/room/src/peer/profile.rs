//! What a seat is working on, in the one spelling two boxes can compare: the repository by its
//! IDENTITY - the root commit and where the remote says it lives - never by the path it was
//! checked out at, because the Mac's checkout is not this box's path.
//!
//! A seat's profile is that plus its branch and the one line it is on, which is the whole of what
//! another box's seat needs in order to be told who it now shares a room with.

use std::collections::BTreeSet;

use crate::seat::SeatState;

/// Where a repository is, as two boxes can agree on it: `github.com/deadtrickster/letibot@1a2b3c4d5e6f`.
///
/// A repository with no remote is `local@<root commit>`: two clones of one bare path still match,
/// and a folder that is nobody's clone is named by nothing a path could say.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct RepoIdentity(String);

impl RepoIdentity {
    /// The identity of a repository whose root commit and remote were read by the caller.
    /// `remote` is what `git config remote.origin.url` answered, empty when there is none.
    pub fn of(root_commit: &str, remote: &str) -> RepoIdentity {
        let root: String = root_commit
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(12)
            .collect();
        let root = if root.is_empty() {
            "unknown".to_string()
        } else {
            root
        };
        match normalise_remote(remote) {
            Some(at) => RepoIdentity(format!("{at}@{root}")),
            None => RepoIdentity(format!("local@{root}")),
        }
    }

    /// An identity a caller already has as text - a profile read back from a peer, or a test's.
    pub fn named(text: &str) -> RepoIdentity {
        RepoIdentity(text.trim().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The folder a reader recognises the repository by: the last segment of its name, without
    /// `.git`. Empty for an identity with no remote, where nothing but the commit is known.
    pub fn label(&self) -> &str {
        let at = self.0.rsplit_once('@').map(|(at, _)| at).unwrap_or("");
        at.rsplit('/').next().unwrap_or("")
    }
}

/// A remote URL as `host/path`, or `None` when it is not one two boxes could agree on.
///
/// `git@github.com:o/r.git`, `https://github.com/o/r` and `ssh://git@github.com:22/o/r.git` are one
/// repository: user, scheme, port and `.git` are how a box reaches it. A PATH remote is dropped:
/// two boxes never spell one path the same way, so it cannot be an identity.
pub fn normalise_remote(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    // What is left of the URL after the scheme's own `//`, if it had one.
    let rest: String = match url.split_once("://") {
        Some((scheme, rest)) => {
            if scheme.eq_ignore_ascii_case("file") {
                return None;
            }
            rest.to_string()
        }
        // `git@host:path` - scp's spelling, which has no scheme and no slashes to split on.
        None => match url.split_once('@') {
            Some((user, rest)) => {
                if user.is_empty() || user.contains('/') {
                    return None;
                }
                let (host, path) = rest.split_once(':')?;
                if host.is_empty() || path.is_empty() {
                    return None;
                }
                format!("{host}/{path}")
            }
            // A bare `host/path` is a remote git writes only for a rewritten URL; a path
            // (`/x`, `./x`, `../x`) is not one.
            None => {
                if url.starts_with('/') || url.starts_with('.') {
                    return None;
                }
                url.to_string()
            }
        },
    };
    // The user, then the host and its optional port, then the path.
    let rest = rest
        .rsplit_once('@')
        .map(|(_, r)| r)
        .unwrap_or(&rest)
        .to_string();
    let (host, path) = rest.split_once('/')?;
    let host = host.split_once(':').map(|(h, _)| h).unwrap_or(host);
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let path = path.trim_end_matches('/');
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{}/{}", host.to_ascii_lowercase(), path))
}

/// What one seat is on: its stable id, the repository by identity, its branch, and the line it is
/// working on. Everything here crosses the wire as it is - none of it is a secret and all of it is
/// what a person would say about the seat in one breath.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct SeatProfile {
    /// `<host>/<local>`, the id lead 70 mints and nothing else.
    pub id: String,
    /// `github.com/o/r@1a2b3c4d`, or `local@1a2b3c4d` for a repository with no remote.
    #[serde(default)]
    pub repo: String,
    /// The folder a reader recognises the repository by - the identity's last segment.
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub branch: String,
    /// The one line the seat is on, as its own task line says it.
    #[serde(default)]
    pub task: String,
    /// The label the seat holds here ([`crate::chat::valid_nick`]): display only, and the id above
    /// stays the address. A peer's roster row is drawn by it and a send still takes the id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub nick: String,
    /// The name the seat answers to in its own box's room - `cc@dead` for a bridge, the handle a
    /// session's title gives it. It is what another box resolves a written name against, and the id
    /// stays the address; empty for a build that did not say.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub handle: String,
    /// What the seat's own box knows about it, forwarded for a peer's roster. Additive: an older
    /// peer sends none and a newer one reads its absence, so the protocol number stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<PeerFacts>,
    /// The project key the seat's OWN box names its project by. A peer's roster carries it as the
    /// seat's `project`, so a reader does not have to guess one from the repository label. Additive
    /// like `facts`: an older peer sends none, and the peer reading none falls back to the match.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// A package: a top-level session this box's tree says a SEAT started rather than a person, in
    /// the one way the room derives it ([`crate::chat::Presence::package`]). A room that lists only
    /// the seats a person started - the fleet - needs the verdict from the box that sees the tree;
    /// the tree of another box is not readable here. Additive: an older peer sends none, and none
    /// reads as not-a-package, which is what it was before the word existed.
    #[serde(default)]
    pub package: bool,
}

/// What a seat's own box knows about it, as much as another box's roster draws: the doing line, the
/// task and branch it is on, and the state it derived. Cheap and safe - never the seat's edits, its
/// raw daemon facts or the contents of a card.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeerFacts {
    /// The seat's doing line, as its own box words it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doing: String,
    /// The in-progress row's title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task: String,
    /// The branch the seat is on.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// The state its own box derived, so a peer draws the same state it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SeatState>,
}

impl SeatProfile {
    pub fn new(
        id: impl Into<String>,
        repo: &RepoIdentity,
        branch: &str,
        task: &str,
    ) -> SeatProfile {
        let label = repo.label().to_string();
        SeatProfile {
            id: id.into(),
            repo: repo.as_str().to_string(),
            label,
            branch: branch.trim().to_string(),
            task: task.trim().to_string(),
            nick: String::new(),
            handle: String::new(),
            facts: None,
            project: String::new(),
            package: false,
        }
    }

    /// The same profile with the label its box draws it by. Never an address: a message goes by
    /// [`SeatProfile::id`].
    pub fn with_nick(mut self, nick: &str) -> SeatProfile {
        self.nick = nick.trim().to_string();
        self
    }

    /// The same profile with the name the seat answers to on its own box. Also not an address: it is
    /// what a person writes, and the room turns it back into the id the way it does a local name.
    pub fn with_handle(mut self, handle: &str) -> SeatProfile {
        self.handle = handle.trim().to_string();
        self
    }

    /// The same profile with the box's own verdict on whether this seat is a package - a seat a
    /// seat started. The fleet reads it to keep packages out of a room of people's seats.
    pub fn with_package(mut self, package: bool) -> SeatProfile {
        self.package = package;
        self
    }

    /// The same profile with what its own box knows about the seat: the doing line, its task and
    /// branch, and the state it derived.
    pub fn with_facts(mut self, facts: PeerFacts) -> SeatProfile {
        self.facts = Some(facts);
        self
    }

    /// The same profile with the project its own box holds it in, by that box's project key.
    pub fn with_project(mut self, project: &str) -> SeatProfile {
        self.project = project.trim().to_string();
        self
    }

    pub fn identity(&self) -> &str {
        &self.repo
    }

    pub fn host(&self) -> &str {
        self.id.split_once('/').map(|(h, _)| h).unwrap_or("")
    }

    /// The one line another seat is told: `<nick> (<host>/<id>, <repo>, <branch>) - <task line>`.
    /// The id stays in the line even when there is a nick: the nick is what a reader says, and the
    /// id is what it writes.
    pub fn line(&self) -> String {
        let repo = if self.label.is_empty() {
            self.repo.as_str()
        } else {
            self.label.as_str()
        };
        let branch = if self.branch.is_empty() {
            "no branch"
        } else {
            self.branch.as_str()
        };
        let seat = if self.nick.is_empty() {
            self.id.clone()
        } else {
            format!("{} ({})", self.nick, self.id)
        };
        let head = if repo.is_empty() {
            format!("{seat} ({branch})")
        } else {
            format!("{seat} ({repo}, {branch})")
        };
        match self.task.is_empty() {
            true => head,
            false => format!("{head} - {}", self.task),
        }
    }
}

/// One of this box's projects, as the mesh has to know it: the room a seat lands in, its
/// repository, and whether it wants introducing to the same repository elsewhere. The identity is
/// handed in because the room crate reads no git; it only compares identities.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectProfile {
    /// The project key a room is named by here.
    pub key: String,
    pub identity: RepoIdentity,
    /// `[peering] introduce = false` in the project's own `leticode.toml`: its seats are not
    /// introduced to the same repository elsewhere, and nobody's are introduced here.
    pub introduce: bool,
}

/// Which peer seats a seat has already been told about, so an introduction is said once.
///
/// Keyed by the seat AND its repository: a seat that moved to another project is a new thing to be
/// told, and one that reconnects on the same one is not news.
#[derive(Debug, Default)]
pub struct Introductions {
    seen: BTreeSet<String>,
}

impl Introductions {
    pub fn new() -> Introductions {
        Introductions::default()
    }

    /// Is this peer's seat news? The first ask is yes, every later one is no.
    pub fn is_new(&mut self, peer: &SeatProfile) -> bool {
        let key = format!("{}|{}", peer.id, peer.repo);
        self.seen.insert(key)
    }

    /// Forget a seat - what a box does when it hears the peer has gone for good, so a seat that
    /// comes back is introduced again.
    pub fn forget(&mut self, id: &str) {
        self.seen.retain(|k| !k.starts_with(&format!("{id}|")));
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_spelling_of_one_remote_is_one_identity() {
        for url in [
            "git@github.com:deadtrickster/letibot.git",
            "https://github.com/deadtrickster/letibot",
            "https://github.com/deadtrickster/letibot.git",
            "https://git@github.com/deadtrickster/letibot.git",
            "ssh://git@github.com:22/deadtrickster/letibot.git",
            "ssh://git@github.com/deadtrickster/letibot/",
        ] {
            assert_eq!(
                normalise_remote(url).as_deref(),
                Some("github.com/deadtrickster/letibot"),
                "{url}"
            );
        }
        // The host is case-blind; the path is not.
        assert_eq!(
            normalise_remote("https://GitHub.com/deadtrickster/letibot").as_deref(),
            Some("github.com/deadtrickster/letibot")
        );
        // A remote that is a path names a place, not a repository: the Mac's checkout is not this
        // box's, so a path is never an identity.
        for url in [
            "",
            "/home/dead/Projects/letibot",
            "./x",
            "file:///srv/git/x.git",
        ] {
            assert_eq!(normalise_remote(url), None, "{url}");
        }
        // And two local clones of one bare repository still meet on the root commit.
        let a = RepoIdentity::of("1a2b3c4d5e6f7a8b", "/srv/one");
        let b = RepoIdentity::of("1a2b3c4d5e6f7a8b9c0d", "/srv/two");
        assert_eq!(a, b);
        assert_eq!(a.as_str(), "local@1a2b3c4d5e6f");
        // A different repository is a different identity, and a different history with one remote
        // is too - the commit is half the answer.
        assert_ne!(
            RepoIdentity::of("aaaaaaaaaaaa", "git@github.com:o/r.git"),
            RepoIdentity::of("bbbbbbbbbbbb", "git@github.com:o/r.git")
        );
        assert_ne!(
            RepoIdentity::of("aaaaaaaaaaaa", "git@github.com:o/r.git"),
            RepoIdentity::of("aaaaaaaaaaaa", "git@github.com:o/other.git")
        );
        assert_eq!(
            RepoIdentity::of("aaaaaaaaaaaa", "git@github.com:o/r.git").label(),
            "r"
        );
    }

    #[test]
    fn a_seat_is_introduced_once_however_often_it_is_heard() {
        let repo = RepoIdentity::of("1a2b3c4d5e6f", "git@github.com:deadtrickster/letibot.git");
        let peer = SeatProfile::new("mac/s-1792", &repo, "main", "provider fixes");
        assert_eq!(peer.line(), "mac/s-1792 (letibot, main) - provider fixes");
        assert_eq!(peer.host(), "mac");
        // A nick is what a reader says, and the id is still in the line it writes to.
        assert_eq!(
            peer.clone().with_nick("cc@letibot").line(),
            "cc@letibot (mac/s-1792) (letibot, main) - provider fixes"
        );
        // An empty branch and task are still one line a person can read.
        assert_eq!(
            SeatProfile::new("mac/s-1", &repo, "", "").line(),
            "mac/s-1 (letibot, no branch)"
        );
        let mut told = Introductions::new();
        assert!(told.is_new(&peer));
        assert!(!told.is_new(&peer));
        assert!(!told.is_new(&peer.clone()), "a reconnect is not news");
        // The same seat on another project IS news: it is working on something else now.
        let other = RepoIdentity::of("ffff", "git@github.com:deadtrickster/rano.git");
        assert!(told.is_new(&SeatProfile::new("mac/s-1792", &other, "main", "")));
        // A seat that left is introduced again when it comes back.
        told.forget("mac/s-1792");
        assert!(told.is_new(&peer));
    }
}
