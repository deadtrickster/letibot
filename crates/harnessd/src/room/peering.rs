//! This box's peering, as the coordinator's owner sets it up: is there a cookie, is peering
//! switched on, where does a project's repository live, and what are this box's seats on.
//!
//! The room crate links the boxes and knows nothing of git or of a config file, and this is the
//! half that does. Nothing here runs unless the operator wrote `~/.config/letibot/cookie`: a box
//! with no cookie is a box whose coordinator is exactly what it was before peering existed.
//!
//! And the room is not the only place a box cut off its LAN is said: the room's line is a chat row
//! in a pane nobody sits in while they work in a session, so the two events that say this box can
//! or cannot announce itself are also **warnings, on the sessions this daemon holds** (see
//! [`beacon_cut`]).

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::Duration;

use crate::leticode_config::PeeringKeys;
use letibot_room::Server;
use letibot_room::peer::cookie;
use letibot_room::peer::{
    Cookie, Peer, PeerConfig, PeerEvent, PeerFacts, ProjectProfile, RepoIdentity, SeatProfile,
};
use letibot_sessionlog::SessionEvent;

/// How often this box re-reads what its seats are on and what its projects are. A seat's task line
/// changes when it says so, and the peer sends a list only when it differs, so this is a poll and
/// not a line per edit.
pub const REFRESH: Duration = Duration::from_secs(10);

/// Where a warning about this box's own peering goes: the daemon's own door, so the site that
/// raises one does not have to hold a registry. `None` is a caller with no session to warn - a
/// test, and the coordinator's own tests, which measure the room.
pub type Warn = Arc<dyn Fn(SessionEvent) + Send + Sync>;

/// Where the cookie lives: `~/.config/letibot/cookie`, beside the file that names the model.
pub fn cookie_path() -> std::path::PathBuf {
    cookie::path_in(
        &letibot_provider::keys::config_file()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| Path::new(".").to_path_buf()),
    )
}

/// Whether this coordinator owns the box's place on its LAN.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lan {
    /// The box's own coordinator, started by `cli::run`: bind, beacon, accept links.
    Own,
    /// A fixture. It holds a real room and measures it, and it is not on the LAN at all.
    ///
    /// This is not a courtesy: a fixture that peered beaconed the box's OWN name from a socket
    /// that dies with the test. Every peer that believed the beacon cut its live link to the real
    /// coordinator to reach a port that was already gone, and came back when the black-hole rule
    /// fired — so one `cargo test -p letibot-harnessd` flapped the fleet's links to that box,
    /// which is what `lab1x1 is on port 34927 now (it was 34235)` was.
    Fixture,
}

/// Open this box's peering and give it to `server`, or say why this box does not peer and answer
/// `None` - which is the ordinary case and not an error.
///
/// The refusal is by name and goes to the log: a cookie at a mode anybody could read is the one
/// thing here that must not be silent, because the operator believes the box is private.
pub fn start(server: &Server, warn: Option<Warn>, lan: Lan) -> Option<Peer> {
    // First, and without reading anything: a fixture has no business on the LAN whatever the
    // operator's config and cookie say, and reading them is itself a side effect on the box.
    if matches!(lan, Lan::Fixture) {
        return None;
    }
    let loaded = crate::leticode_config::load_user_keeping_last_good();
    for w in &loaded.warnings {
        eprintln!("harnessd: {w}");
    }
    if matches!(loaded.kept, crate::leticode_config::Kept::Defaults)
        && let Some(why) = &loaded.error
    {
        eprintln!("harnessd: leticode.toml: {why} - this box does not peer");
        return None;
    }
    let user = loaded.config;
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
    let config = config_of(server.seat_host(), cookie, &user.peering);
    let bind = config.bind;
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
    server.with_peer(peer.clone(), forwarded(events, warn));
    publish(server, &peer);
    eprintln!(
        "harnessd: peering as {} on {}:{} - a box with this LAN's cookie may link to it",
        peer.host(),
        bind,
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

/// The link settings `[peering]` in the user file asks for. `bind` and `announce` are how a box
/// whose links arrive through ssh forwards keeps its port and its beacons off the LAN.
pub fn config_of(host: impl Into<String>, cookie: Cookie, keys: &PeeringKeys) -> PeerConfig {
    let mut config = PeerConfig::new(host, cookie);
    if let Some(port) = keys.port {
        config = config.with_port(port);
    }
    if let Some(port) = keys.group_port {
        let group = keys
            .group
            .as_deref()
            .and_then(|g| g.parse().ok())
            .unwrap_or(config.group);
        config = config.at_group(group, port);
    }
    if !keys.named.is_empty() {
        // A box that names its peers does not wait to be found. `[peering] peers` is the
        // operator's own answer to a LAN whose beacons do not get out - a Mac that has not granted
        // Local Network is the case this exists for - and it is read here rather than in the room
        // crate, which knows no config file.
        eprintln!(
            "harnessd: peering dials {} named peer(s): {}",
            keys.named.len(),
            keys.named
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        config = config.with_named(keys.named.clone());
    }
    if let Some(bind) = keys.bind {
        config = config.with_bind(bind);
    }
    if !keys.announces() {
        eprintln!("harnessd: [peering] announce = false - no beacons, only the named peers");
        config = config.without_announce();
    }
    config
}

/// What a session is told when this box cannot announce itself on the LAN. The room says the same
/// fact as a blocker in its host room, and that is a chat row in a pane nobody has open while they
/// work in a session: a box that lost its Local Network grant logged 2 848 failed sends over an
/// hour and a half with no link at all, and nobody read it. This is the same fact on the session's
/// own log, in the register a failure is drawn in, with the move that fixes it.
pub fn beacon_cut(why: &str) -> SessionEvent {
    SessionEvent::warning(
        "beacon_cut",
        format!(
            "{why}\n\nNo link to another box can come up while a beacon cannot get out, so every \
             seat on another box is unreachable from this one. The room's own notice says the same \
             thing in its chat pane; this is the copy for the session you are reading."
        ),
    )
}

/// The other half: the box can announce itself again, or a link came up. Said once per outage, and
/// never without the failure it answers, so a box that flaps leaves one pair rather than a stream.
pub fn beacon_back(why: &str) -> SessionEvent {
    SessionEvent::warning(
        "beacon_back",
        format!(
            "this box can announce itself on the LAN again ({why}). Links to the other boxes this \
             LAN holds come back on their own; nothing here needs a person unless they stay away."
        ),
    )
}

/// How many peer events may wait for the room behind the copy that warns a session. Past it the
/// peer's own queue fills and counts its drops, which is the behaviour it already had: nothing
/// here is allowed to make a stopped room grow memory.
const FORWARDED: usize = 256;

/// Hand every peer event on to the room, and the two that say this box can or cannot announce
/// itself also to `warn`. Without a `warn` the channel is passed through untouched.
fn forwarded(events: Receiver<PeerEvent>, warn: Option<Warn>) -> Receiver<PeerEvent> {
    let Some(warn) = warn else {
        return events;
    };
    let (to_room, room) = sync_channel(FORWARDED);
    std::thread::spawn(move || {
        while let Ok(event) = events.recv() {
            match &event {
                PeerEvent::BeaconCut { why } => warn(beacon_cut(why)),
                PeerEvent::BeaconBack => warn(beacon_back("the beacon is getting out again")),
                _ => {}
            }
            // The room acts on it AFTER the session is warned, so a room whose chat lock is held
            // for a page cannot delay the row a person is waiting to see.
            if to_room.send(event).is_err() {
                break;
            }
        }
    });
    room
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
            SeatProfile::new(row.id, &identity, &row.branch, &row.task)
                .with_nick(&row.nick)
                .with_handle(&row.handle)
                .with_project(&row.project)
                .with_package(row.package)
                .with_facts(PeerFacts {
                    doing: row.doing,
                    task: row.task.clone(),
                    branch: row.branch.clone(),
                    state: Some(row.state),
                })
        })
        .collect();
    peer.publish_projects(projects);
    peer.publish(seats);
}

/// A repository by its identity: the first commit of its history and where its remote says it
/// lives - never the path, because the other box checked it out somewhere else.
///
/// The repository is the project ROOT's, which need not be a checkout: `~/Projects/letibot` holds
/// `letibot/` and the worktrees cut beside it, and its identity is that repository's.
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

/// Does this project's own `leticode.toml` opt out of introductions? A file that will not parse
/// keeps its last good copy; with none at all, the project's own business and the session already
/// says so: here it means *in*.
fn introduce_here(root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return true;
    }
    match crate::leticode_config::LeticodeConfig::discover(root) {
        Some(path) => {
            let loaded = crate::leticode_config::LeticodeConfig::load_keeping_last_good(
                &path,
                crate::leticode_config::Level::Project,
            );
            for w in &loaded.warnings {
                eprintln!("harnessd: {w}");
            }
            loaded.config.peering.introduces()
        }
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

    /// The operator's own layout: `~/Projects/letibot` is not a checkout and holds the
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

    /// A box whose links come through ssh forwards binds loopback and sends no beacons; a box
    /// that says nothing listens everywhere and beacons, as before the keys existed.
    #[test]
    fn bind_and_announce_reach_the_link_settings() {
        use std::net::{IpAddr, Ipv4Addr};
        let keys = PeeringKeys {
            port: Some(47100),
            bind: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            announce: Some(false),
            named: vec!["127.0.0.1:47101".parse().unwrap()],
            ..PeeringKeys::default()
        };
        let config = config_of("lab2x1", Cookie::of("a cookie for the test"), &keys);
        assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(!config.announce);
        assert_eq!(config.port, 47100);
        assert_eq!(config.named, keys.named);

        let config = config_of(
            "lab2x1",
            Cookie::of("a cookie for the test"),
            &PeeringKeys::default(),
        );
        assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert!(config.announce);
    }

    /// The listener a loopback bind opens answers on 127.0.0.1 and not on another address of the
    /// box: 127.0.0.2 is loopback on Linux too, and a wildcard listener would take it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_loopback_bind_opens_a_loopback_listener() {
        use std::net::{IpAddr, Ipv4Addr, TcpStream};
        let keys = PeeringKeys {
            bind: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            announce: Some(false),
            ..PeeringKeys::default()
        };
        let (peer, _events) = Peer::open(config_of(
            "lab2x1",
            Cookie::of("a cookie for the test"),
            &keys,
        ))
        .unwrap();
        let port = peer.port();
        let here = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
        let other = TcpStream::connect((Ipv4Addr::new(127, 0, 0, 2), port));
        peer.stop();
        assert!(here.is_ok(), "{here:?}");
        assert!(other.is_err(), "a loopback bind answered on 127.0.0.2");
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

    /// One session, as `Registry::create` wants it: nothing here opens a harness.
    fn a_session() -> (
        std::sync::Arc<letibot_sessionlog::registry::Registry>,
        std::sync::Arc<letibot_sessionlog::hub::Hub>,
    ) {
        let registry = letibot_sessionlog::registry::Registry::new();
        let hub = registry
            .create(
                "s1",
                "the room",
                letibot_sessionlog::registry::SessionWiring {
                    model: "m".into(),
                    dialect: "d".into(),
                    endpoint: "http://127.0.0.1:1".into(),
                    workspace: "/w".into(),
                },
            )
            .expect("a session");
        (registry, hub)
    }

    /// A box whose beacon cannot get out for the bound - two minutes on a box, a few ticks here -
    /// warns the session a person is reading, in the failure register, with the move that fixes it.
    /// The room's blocker line is the other copy of the same fact, and it is a chat row.
    #[test]
    fn a_beacon_that_cannot_get_out_for_the_bound_warns_the_session() {
        use letibot_room::peer::beacon::{Cadence, Watch};

        let (registry, hub) = a_session();
        let mut watch = Watch::new(Cadence {
            every_ms: 1_000,
            reopen_after: 2,
            backoff_ms: 2_000,
            backoff_max_ms: 4_000,
            // `Cadence::default`'s is 120 000, which is the bound this row is about; a test that
            // waited it out would not be a test.
            cut_after_ms: 3_000,
            summary_ms: 60_000,
        });
        let why = "No route to host (os error 65)";
        // A box with no link: `linked` is what the room counts, and a box with one is not this.
        let mut cut = None;
        for tick in 0..10u64 {
            let asked = watch.failed(tick * 1_000, "239.255.41.7", why, 0);
            if let Some(line) = asked.cut {
                cut = Some(line);
                break;
            }
        }
        let cut = cut.expect("a box cut off past the bound is told so");
        assert!(
            cut.contains("has not been able to announce itself on the LAN"),
            "{cut}"
        );

        // What the daemon does with it: the room's own event, warned on every session it holds.
        let event = forwarded(
            {
                let (tx, rx) = sync_channel(4);
                tx.send(PeerEvent::BeaconCut { why: cut.clone() })
                    .expect("the peer's queue");
                drop(tx);
                rx
            },
            Some(std::sync::Arc::new({
                let registry = std::sync::Arc::clone(&registry);
                move |event| {
                    registry.broadcast(event);
                }
            })),
        );
        // The room still gets its event, which is the half that must not be lost to the warning.
        assert!(matches!(
            event.recv_timeout(Duration::from_secs(5)),
            Ok(PeerEvent::BeaconCut { .. })
        ));

        let warned: Vec<(String, String)> = hub
            .retained()
            .iter()
            .filter_map(|e| letibot_sessionlog::warning::warned_of(&e.event))
            .collect();
        let found = warned
            .iter()
            .find(|(code, _)| code == "beacon_cut")
            .unwrap_or_else(|| panic!("the session was not warned: {warned:?}"));
        // The sentence a person reads: what failed, and what it costs them.
        assert!(found.1.contains(why), "{}", found.1);
        assert!(
            found.1.contains("No link to another box can come up"),
            "{}",
            found.1
        );
        // And it is a failure, not housekeeping: the register picks the colour, and this is the
        // one answer to *is this red*.
        let class = letibot_sessionlog::warning::class("beacon_cut");
        assert!(class.is_failure(), "{class:?}");
    }

    /// And the recovery closes it: one `beacon_back` per outage, so a box that flaps leaves a pair
    /// rather than a stream.
    #[test]
    fn a_beacon_that_gets_out_again_says_so_once() {
        let (registry, hub) = a_session();
        let event = forwarded(
            {
                let (tx, rx) = sync_channel(4);
                tx.send(PeerEvent::BeaconBack).expect("the peer's queue");
                drop(tx);
                rx
            },
            Some(std::sync::Arc::new({
                let registry = std::sync::Arc::clone(&registry);
                move |event| {
                    registry.broadcast(event);
                }
            })),
        );
        assert!(matches!(
            event.recv_timeout(Duration::from_secs(5)),
            Ok(PeerEvent::BeaconBack)
        ));
        let codes: Vec<String> = hub
            .retained()
            .iter()
            .filter_map(|e| letibot_sessionlog::warning::warned_of(&e.event))
            .map(|(code, _)| code)
            .collect();
        assert_eq!(codes, vec!["beacon_back".to_string()], "{codes:?}");
    }

    /// A daemon that holds no session - a coordinator opened by a test - passes the events through
    /// untouched rather than starting a thread to warn nobody.
    #[test]
    fn no_session_to_warn_is_the_channel_it_was_given() {
        let (tx, rx) = sync_channel(4);
        let out = forwarded(rx, None);
        tx.send(PeerEvent::BeaconBack).expect("the peer's queue");
        assert!(matches!(out.recv(), Ok(PeerEvent::BeaconBack)));
    }
}
