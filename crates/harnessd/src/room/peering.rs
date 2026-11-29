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

use letibot_room::Server;
use letibot_room::peer::cookie;
use letibot_room::peer::{
    Cookie, Peer, PeerConfig, PeerEvent, ProjectProfile, RepoIdentity, SeatProfile,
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

/// Open this box's peering and give it to `server`, or say why this box does not peer and answer
/// `None` - which is the ordinary case and not an error.
///
/// The refusal is by name and goes to the log: a cookie at a mode anybody could read is the one
/// thing here that must not be silent, because the operator believes the box is private.
pub fn start(server: &Server, warn: Option<Warn>) -> Option<Peer> {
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
    if !user.peering.named.is_empty() {
        // A box that names its peers does not wait to be found. `[peering] peers` is the
        // operator's own answer to a LAN whose beacons do not get out - a Mac that has not granted
        // Local Network is the case this exists for - and it is read here rather than in the room
        // crate, which knows no config file.
        eprintln!(
            "harnessd: peering dials {} named peer(s): {}",
            user.peering.named.len(),
            user.peering
                .named
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        config = config.with_named(user.peering.named.clone());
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
    server.with_peer(peer.clone(), forwarded(events, warn));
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
            ProjectProfile {
                identity: identity_of(Path::new(&root)).unwrap_or_default(),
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
/// `None` when the folder is not a git checkout with a commit, which is a project whose seats are
/// matched with nobody and introduced to nobody.
pub fn identity_of(root: &Path) -> Option<RepoIdentity> {
    if root.as_os_str().is_empty() || !root.is_dir() {
        return None;
    }
    let commit = git(root, &["rev-list", "--max-parents=0", "HEAD"])?;
    let remote = git(root, &["config", "--get", "remote.origin.url"]).unwrap_or_default();
    Some(RepoIdentity::of(&commit, &remote))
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
