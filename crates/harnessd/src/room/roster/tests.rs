//! The tree, as a function of six values - the grouping, pinned without a registry, a store or
//! a git. `crates/harnessd/tests/room_tree.rs` is the same rules through a real daemon; this is the
//! part a diff can be read against.

use super::*;

const PROJECT: &str = "/home/dead/Projects/letibot/letibot";

fn row<'a>(session: &'a str, title: &'a str, parent: Option<&'a str>) -> Row<'a> {
    Row {
        session,
        title,
        parent,
        workspace: PROJECT,
        origin: letibot_sessionlog::SessionOrigin::Operator,
        live: true,
        moved_ms: 0,
    }
}

/// A session a bridge started hangs off the SEAT's own conversation (`cc-<id>`), which the store
/// knows as a name and no row answers to. It is a TOP row: the room addresses a member by its id
/// only at the top level (`Server::is_known`), so drawn as a child of a row nobody has, the seat
/// that started it could not reach it - measured after an `/mcp` reconnect, where the seat's own
/// session was `unknown addressee` while the picker drew it at the top.
#[test]
fn a_session_whose_parent_is_no_session_is_a_top_row() {
    let rows = vec![
        row(
            "s-1796240626602244915",
            "the cache tier",
            Some("cc-1791000000000000000"),
        ),
        row("s-plain", "nobody's child", None),
    ];
    let members = members_of(&rows, &letibot_room::project_key(PROJECT), |_| {
        PROJECT.to_string()
    });
    let found: Vec<(&str, Group, u32, Option<&str>)> = members
        .iter()
        .map(|m| (m.session.as_str(), m.group, m.depth, m.parent.as_deref()))
        .collect();
    assert_eq!(
        found,
        vec![
            ("s-plain", Group::Top, 0, None),
            ("s-1796240626602244915", Group::Top, 0, None),
        ],
        "a parent this tree does not hold is no parent: the row is at the top"
    );
    // And it is addressable by the name a person types, which only a top row gets.
    assert!(
        members
            .iter()
            .any(|m| m.session == "s-1796240626602244915" && m.handle == "the-cache-tier"),
        "a top row is named by its slug: {members:?}"
    );
}

/// The seat that started a package is said on the row, so the room knows whom the package may
/// write to without asking. Two facts can say it - the parent edge that names no row, and the
/// store's `starter` for the top of a chain - and a subagent of a package carries the same seat,
/// because it works for the seat that opened the work.
#[test]
fn a_rows_starter_is_the_seat_its_chain_hangs_from() {
    let rows = vec![
        row("s-pkg", "the gate", Some("lab2x1/cc-7a1c4d2e")),
        row("s-pkg-sub-1", "its child", Some("s-pkg")),
        row("s-written", "no edge left", None),
        row("s-plain", "nobody's child", None),
    ];
    let mut members = members_of(&rows, &letibot_room::project_key(PROJECT), |_| {
        PROJECT.to_string()
    });
    let mut starters: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    starters.insert("s-written".to_string(), "cc@letibot-d5d".to_string());
    join_starters(&rows, &starters, &mut members);
    let found: std::collections::BTreeMap<&str, Option<&str>> = members
        .iter()
        .map(|m| (m.session.as_str(), m.starter.as_deref()))
        .collect();
    assert_eq!(
        found,
        [
            ("s-plain", None),
            ("s-pkg", Some("lab2x1/cc-7a1c4d2e")),
            ("s-pkg-sub-1", Some("lab2x1/cc-7a1c4d2e")),
            ("s-written", Some("cc@letibot-d5d")),
        ]
        .into_iter()
        .collect::<std::collections::BTreeMap<&str, Option<&str>>>(),
        "the seat is on the row of the package and of its tree, and on no other: {found:?}"
    );
}

/// The four kinds of row the operator's sentence names, in one list: the project's own
/// sessions, a subagent at depth 2, and the review queue's session under `system`.
#[test]
fn the_project_s_own_sessions_their_subagents_and_its_system_agent() {
    let rows = vec![
        row("s-a", "the habr article", None),
        row("s-a-sub-1", "the rust rewrite", Some("s-a")),
        row("s-a-sub-2", "the second look", Some("s-a-sub-1")),
        row("s-gatekeeper-aaaaaaaaaaaa", "review queue", None),
    ];
    let members = members_of(&rows, &letibot_room::project_key(PROJECT), |_| {
        PROJECT.to_string()
    });
    let found: Vec<(&str, Group, u32)> = members
        .iter()
        .map(|m| (m.session.as_str(), m.group, m.depth))
        .collect();
    assert_eq!(
        found,
        vec![
            ("s-a", Group::Top, 0),
            ("s-a-sub-1", Group::Sub, 1),
            // Depth 2 - the row the tree draws one level further down, and the room holds it.
            ("s-a-sub-2", Group::Sub, 2),
            ("s-gatekeeper-aaaaaaaaaaaa", Group::Gatekeeper, 0),
        ],
        "the project's own sessions first, then `system`"
    );
    // The name the tree draws a gatekeeper under - `<project>/<system>/<gatekeepers>`.
    let gate = &members[3];
    assert_eq!(
        gate.where_in("letibot"),
        "letibot/system/gatekeepers",
        "a system agent hangs under `system`, not under the project"
    );
    assert_eq!(members[0].where_in("letibot"), "letibot");
}

/// Two projects do not leak into each other - the room's key is the project's, so the roster of
/// one holds none of the other's rows.
#[test]
fn a_row_of_another_project_is_not_in_this_one_s_roster() {
    let other = "/home/dead/Projects/stroppy-io/stroppy";
    let rows = vec![
        row("s-a", "here", None),
        Row {
            session: "s-b",
            title: "there",
            parent: None,
            workspace: other,
            origin: letibot_sessionlog::SessionOrigin::Operator,
            live: true,
            moved_ms: 0,
        },
    ];
    let project_of = |w: &str| w.to_string();
    let here = members_of(&rows, &letibot_room::project_key(PROJECT), project_of);
    assert_eq!(here.len(), 1);
    assert_eq!(here[0].session, "s-a");
    let there = members_of(&rows, &letibot_room::project_key(other), project_of);
    assert_eq!(there.len(), 1);
    assert_eq!(there[0].session, "s-b");
}

/// A child hangs under the project of the ROOT of its chain, even when its own workspace is
/// somewhere else - a review clone under `/tmp`, a worktree beside the repository.
#[test]
fn a_child_of_another_workspace_is_placed_by_its_root() {
    let rows = vec![
        row("s-a", "the project", None),
        Row {
            session: "s-a-sub-1",
            title: "a review clone",
            parent: Some("s-a"),
            workspace: "/tmp/letibot-review-clones/review-7",
            origin: letibot_sessionlog::SessionOrigin::Queue,
            live: true,
            moved_ms: 0,
        },
    ];
    // The clone is not in any repository, so its own workspace would be its own project - and the
    // ROOT is what says otherwise.
    let project_of = |w: &str| w.to_string();
    let members = members_of(&rows, &letibot_room::project_key(PROJECT), project_of);
    assert_eq!(
        members
            .iter()
            .map(|m| m.session.as_str())
            .collect::<Vec<_>>(),
        vec!["s-a", "s-a-sub-1"],
        "a child's own workspace is not its project"
    );
    // And a queue-origin child of the project is a REVIEWER, not a second gatekeeper.
    assert_eq!(members[1].group, Group::Reviewer);
}

/// A gatekeeper is `gatekeepers`, and everything under it is a `reviewer` - the order the tree
/// reads its marks in, which is what keeps one queue from being drawn as three.
#[test]
fn the_gatekeeper_is_the_queue_and_its_children_are_reviewers() {
    let rows = vec![
        row("s-gatekeeper-aaaaaaaaaaaa", "", None),
        row(
            "s-gatekeeper-aaaaaaaaaaaa-sub-1",
            "",
            Some("s-gatekeeper-aaaaaaaaaaaa"),
        ),
        row(
            "s-gatekeeper-aaaaaaaaaaaa-sub-2",
            "",
            Some("s-gatekeeper-aaaaaaaaaaaa-sub-1"),
        ),
    ];
    let members = members_of(&rows, &letibot_room::project_key(PROJECT), |_| {
        PROJECT.to_string()
    });
    let groups: Vec<Group> = members.iter().map(|m| m.group).collect();
    assert_eq!(
        groups,
        vec![Group::Gatekeeper, Group::Reviewer, Group::Reviewer],
        "a reviewer of a reviewer is still a reviewer"
    );
    // A row with no title is its folder and a short id.
    assert_eq!(members[0].label, "letibot …aaaaaaaa");
}

/// The notes keeper is its own group - it is a child of nobody, it repairs memory and it runs
/// nothing, so drawing it as a subagent would say it works for a session.
#[test]
fn the_notes_keeper_is_a_keeper_and_a_brief_is_a_reviewer() {
    let keeper = format!(
        "{} please repair the notes",
        letibot_sessionlog::NOTES_KEEPER_TITLE_PREFIX
    );
    let review = format!(
        "{} review this branch",
        letibot_sessionlog::GATEKEEPER_TITLE_PREFIX
    );
    let rows = vec![
        row("s-keeper-1", &keeper, None),
        row("s-review-1", &review, None),
    ];
    let members = members_of(&rows, &letibot_room::project_key(PROJECT), |_| {
        PROJECT.to_string()
    });
    let group = |session: &str| {
        members
            .iter()
            .find(|m| m.session == session)
            .map(|m| m.group)
            .unwrap_or_else(|| panic!("no member {session}"))
    };
    assert_eq!(group("s-keeper-1"), Group::Keeper);
    assert_eq!(group("s-review-1"), Group::Reviewer);
}

/// The roster is the box as it is: a session that stopped over a day ago leaves it, and one that
/// runs again is live and rejoins.
#[test]
fn a_stopped_session_leaves_the_roster_after_a_day_and_rejoins() {
    let now = 1_000_000_000_000u64;
    assert!(in_the_roster(true, 0, now), "a live session is always here");
    assert!(
        in_the_roster(false, now - 1_000, now),
        "stopped a moment ago"
    );
    assert!(
        in_the_roster(false, now - STOPPED_AFTER_MS + 1_000, now),
        "inside the day"
    );
    assert!(
        !in_the_roster(false, now - STOPPED_AFTER_MS, now),
        "a day old is out"
    );
    assert!(!in_the_roster(false, 0, now), "no activity date is out");
    assert!(
        in_the_roster(true, now - 30 * STOPPED_AFTER_MS, now),
        "and a session that runs again is live, however old its last row"
    );
}

/// A folder outside any repository is its own project, so a session there has a room. Only an
/// empty or missing workspace is the box's room.
#[test]
fn a_workspace_outside_a_repository_is_its_own_project() {
    let dir = std::env::temp_dir().join(format!("letibot-roster-norepo-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    let roster = Roster::new(letibot_sessionlog::registry::Registry::new());
    let found = roster.project_of(&dir.display().to_string());
    assert_eq!(
        letibot_room::project_key(&found),
        letibot_room::project_key(&dir.display().to_string()),
        "a scratch folder keys its own room"
    );
    assert_eq!(roster.project_of(""), "");
    assert_eq!(roster.project_of("/definitely/not/here"), "");

    let at = dir.display().to_string();
    let rows = vec![Row {
        session: "s-a",
        title: "here",
        parent: None,
        workspace: &at,
        origin: letibot_sessionlog::SessionOrigin::Operator,
        live: true,
        moved_ms: 0,
    }];
    let project_of = |w: &str| roster.project_of(w);
    let key = letibot_room::project_key(&at);
    assert_eq!(members_of(&rows, &key, project_of).len(), 1);
    assert!(members_of(&rows, "", project_of).is_empty());
    assert!(members_of(&rows, &letibot_room::project_key(PROJECT), project_of).is_empty());
}

/// A child, and a queue reviewer, join the project room of the chain's root, not their own temp
/// folder's. A top-level session in a plain folder is its own project.
#[test]
fn a_child_and_a_gatekeeper_join_their_roots_project_room() {
    let base = std::env::temp_dir().join(format!("letibot-roster-root-{}", std::process::id()));
    let project = base.join("proj");
    let clone = base.join("clone");
    std::fs::create_dir_all(&project).expect("a project");
    std::fs::create_dir_all(&clone).expect("a clone");
    let roster = Roster::new(letibot_sessionlog::registry::Registry::new());
    let want = letibot_room::project_key(&project.display().to_string());
    let top = roster.room_key_of("s-top", None, &project.display().to_string());
    assert_eq!(top, want, "a plain folder is its own project");
    // The child is not in the registry yet, so its parent's row is absent too: the own-workspace
    // answer is what a dangling chain gives, and the registry-backed chain is `project_of_session`.
    let child = roster.room_key_of("s-child", Some("s-top"), &clone.display().to_string());
    assert_ne!(child, "");
    let gate_id = letibot_sessionlog::gatekeeper_session(&project);
    let gate = roster.room_key_of(&gate_id, None, &clone.display().to_string());
    assert_eq!(gate, want, "a gatekeeper carries its project's key");
    let (ps, cs) = (project.display().to_string(), clone.display().to_string());
    let rows = vec![
        Row {
            session: "s-top",
            title: "",
            parent: None,
            workspace: &ps,
            origin: letibot_sessionlog::SessionOrigin::Operator,
            live: true,
            moved_ms: 0,
        },
        Row {
            session: "s-child",
            title: "",
            parent: Some("s-top"),
            workspace: &cs,
            origin: letibot_sessionlog::SessionOrigin::Operator,
            live: true,
            moved_ms: 0,
        },
    ];
    assert_eq!(
        letibot_room::project_key(&roster.project_of_session(&rows, "s-child")),
        want,
        "a child under a temp dir is in its root's room"
    );
}

/// A package a Claude/MCP seat started, and everything under it, are in the project the package
/// works in. Its chain ends at the SEAT - which is no row - so the top row the store holds is the
/// package itself, and a child's own workspace (which can be a review clone of another repository)
/// does not place it anywhere.
#[test]
fn a_package_and_its_children_are_in_the_projects_room() {
    let base = std::env::temp_dir().join(format!("letibot-roster-package-{}", std::process::id()));
    let project = base.join("proj");
    let clone = base.join("review-clone");
    std::fs::create_dir_all(&project).expect("a project");
    std::fs::create_dir_all(&clone).expect("a review clone");
    let roster = Roster::new(letibot_sessionlog::registry::Registry::new());
    let want = letibot_room::project_key(&project.display().to_string());
    let (ps, cs) = (project.display().to_string(), clone.display().to_string());
    let rows = vec![
        Row {
            session: "s-package",
            title: "planner-loop",
            parent: Some("cc-7a1c4d2e"),
            workspace: &ps,
            origin: letibot_sessionlog::SessionOrigin::Package,
            live: true,
            moved_ms: 0,
        },
        Row {
            session: "s-child",
            title: "",
            parent: Some("s-package"),
            workspace: &cs,
            origin: letibot_sessionlog::SessionOrigin::Package,
            live: true,
            moved_ms: 0,
        },
    ];
    assert_eq!(
        letibot_room::project_key(&roster.project_of_session(&rows, "s-package")),
        want,
        "a package's own workspace keys its room"
    );
    assert_eq!(
        letibot_room::project_key(&roster.project_of_session(&rows, "s-child")),
        want,
        "a child is placed by the package, not by its own review clone"
    );
    // And the room's roster holds both, for the same reason: the root of the child's chain is the
    // package, so the workspace read is the package's.
    let members = members_of(&rows, &want, |w| roster.project_of(w));
    let ids: Vec<&str> = members.iter().map(|m| m.session.as_str()).collect();
    assert_eq!(ids, vec!["s-package", "s-child"], "{members:?}");
    // A package is a top row (its parent is no row), and its child hangs under it.
    assert_eq!(members[0].group, Group::Top, "{:?}", members[0]);
    assert_eq!(members[1].group, Group::Sub, "{:?}", members[1]);
    // Before the store holds the row at all, the workspace the open was given stands in for it.
    assert_eq!(roster.room_key_of("s-package", None, &ps), want);
}

/// A named top-level session is a member by the slug of its name. Unnamed, a subagent, a slug
/// that reads as an id, a bridge alias and a slug two sessions share are not.
#[test]
fn a_named_top_level_session_is_a_member_by_its_slug() {
    let rows = vec![
        row("s-a", "Stroppy Conformity", None),
        row("s-b", "stroppy-conformity", None),
        row("s-g", "the cache tier", None),
        row("s-c", "", None),
        row("s-d", "s-looks-like-an-id", None),
        row("s-e", "claude code", None),
        row("s-f", "claude-code", None),
        row("s-a-sub", "the rust rewrite", Some("s-a")),
    ];
    let members = members_of(&rows, &letibot_room::project_key(PROJECT), |_| {
        PROJECT.to_string()
    });
    let handle = |id: &str| {
        members
            .iter()
            .find(|m| m.session == id)
            .map(|m| m.handle.as_str())
            .unwrap_or("?")
    };
    assert_eq!(
        handle("s-g"),
        "the-cache-tier",
        "a slug one seat has is its name"
    );
    assert_eq!(
        handle("s-a"),
        "",
        "a slug two sessions share names neither of them"
    );
    assert_eq!(
        handle("s-b"),
        "",
        "a slug two sessions share names neither of them"
    );
    assert_eq!(handle("s-c"), "");
    assert_eq!(handle("s-d"), "");
    assert_eq!(handle("s-e"), "", "`claude-code` is a bridge alias");
    assert_eq!(handle("s-f"), "");
    assert_eq!(handle("s-a-sub"), "", "a subagent is not addressed by name");
}

/// Two packages a seat started from one brief carry the same title, word for word: the slug is
/// nobody's handle, and each seat prints its own id. Handing the slug to whichever row the store
/// listed first moved the label between the seats whenever the listing order changed, and a dm
/// written to it reached the wrong one.
#[test]
fn two_packages_of_one_brief_share_no_handle() {
    let shared = "cc-letibot-d5d-rules-letibot-build-design-opus-b";
    let rows = vec![
        Row {
            session: "s-1798458941624212046",
            title: shared,
            parent: None,
            workspace: PROJECT,
            origin: letibot_sessionlog::SessionOrigin::Package,
            live: true,
            moved_ms: 0,
        },
        Row {
            session: "s-1798403759014271358",
            title: shared,
            parent: None,
            workspace: PROJECT,
            origin: letibot_sessionlog::SessionOrigin::Package,
            live: true,
            moved_ms: 0,
        },
    ];
    let members = members_of(&rows, &letibot_room::project_key(PROJECT), |_| {
        PROJECT.to_string()
    });
    assert_eq!(members.len(), 2, "{members:?}");
    assert!(
        members.iter().all(|m| m.handle.is_empty()),
        "the slug two seats share is no seat's handle: {members:?}"
    );
    // What the room prints for each is its own id, so the two are distinct.
    let printed: Vec<&str> = members
        .iter()
        .map(|m| match m.handle.is_empty() {
            true => m.session.as_str(),
            false => m.handle.as_str(),
        })
        .collect();
    assert_ne!(printed[0], printed[1], "{printed:?}");
}

mod cached {
    use super::*;
    use letibot_sessionlog::SessionWiring;
    use letibot_sessionlog::registry::{SessionSource, StoredBrief};

    /// A store of rows that counts how often it is listed and takes a rename.
    struct Store {
        rows: Mutex<Vec<StoredBrief>>,
        lists: std::sync::atomic::AtomicUsize,
    }

    impl SessionSource for Store {
        fn list(&self) -> Vec<StoredBrief> {
            self.lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.rows.lock().unwrap().clone()
        }
        fn set_title(&self, id: &str, title: &str) -> Result<(), String> {
            for r in self.rows.lock().unwrap().iter_mut() {
                if r.session_id == id {
                    r.title = title.to_string();
                }
            }
            Ok(())
        }
    }

    fn brief(id: &str, title: &str, workspace: &str) -> StoredBrief {
        StoredBrief {
            session_id: id.into(),
            title: title.into(),
            items: 0,
            // As recent as the listing is: a stored row older than a day is not in the roster, so a
            // fixture that means "a session this daemon does not hold" has to be a fresh one.
            last_activity_ms: letibot_sessionlog::registry::now_ms(),
            wiring: SessionWiring {
                workspace: workspace.into(),
                ..Default::default()
            },
            parent_session_id: None,
            context_tokens: None,
            context_cached: None,
            stored_end: None,
            nags_paused: None,
            waits_on_operator: 0,
            pending: Vec::new(),
            slug: String::new(),
            role: String::new(),
            origin: Default::default(),
            forked_from: None,
        }
    }

    struct World {
        roster: Arc<Roster>,
        registry: Arc<Registry>,
        store: Arc<Store>,
        key: String,
        dir: String,
    }

    fn world(stored: usize) -> World {
        let dir = std::env::temp_dir()
            .join(format!(
                "letibot-roster-cache-{}-{stored}",
                std::process::id()
            ))
            .join("proj");
        std::fs::create_dir_all(&dir).expect("a project");
        let dir = dir.display().to_string();
        let other = std::env::temp_dir().display().to_string();
        let mut rows: Vec<StoredBrief> = (0..stored)
            .map(|i| brief(&format!("s-old-{i}"), "", &other))
            .collect();
        rows.push(brief("s-mine", "mine", &dir));
        let store = Arc::new(Store {
            rows: Mutex::new(rows),
            lists: Default::default(),
        });
        let registry = Registry::new();
        registry.set_source(store.clone());
        let roster = Roster::new(registry.clone());
        let canon = std::fs::canonicalize(&dir).unwrap().display().to_string();
        World {
            key: letibot_room::project_key(&canon),
            roster,
            registry,
            store,
            dir,
        }
    }

    fn ids(w: &World) -> Vec<String> {
        w.roster
            .members(&w.key)
            .into_iter()
            .map(|m| m.session)
            .collect()
    }

    fn lists(w: &World) -> usize {
        w.store.lists.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn asking_again_does_not_list_the_store() {
        let w = world(300);
        assert_eq!(ids(&w), ["s-mine"]);
        for _ in 0..50 {
            w.roster.members(&w.key);
            w.roster.root(&w.key);
        }
        assert_eq!(lists(&w), 1, "one listing served every ask");
    }

    #[test]
    fn a_new_session_appears() {
        let w = world(50);
        assert_eq!(ids(&w), ["s-mine"]);
        w.registry
            .create_under(
                "s-new",
                "fresh",
                SessionWiring {
                    workspace: w.dir.clone(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert!(ids(&w).contains(&"s-new".to_string()));
    }

    #[test]
    fn a_rename_shows() {
        let w = world(50);
        assert_eq!(w.roster.members(&w.key)[0].label, "mine");
        w.registry.rename("s-mine", "renamed").unwrap();
        assert_eq!(w.roster.members(&w.key)[0].label, "renamed");
    }

    #[test]
    fn a_close_leaves_the_live_mark() {
        let w = world(50);
        w.registry
            .create_under(
                "s-live",
                "live",
                SessionWiring {
                    workspace: w.dir.clone(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let live = |w: &World| {
            w.roster
                .members(&w.key)
                .into_iter()
                .find(|m| m.session == "s-live")
                .map(|m| m.live)
        };
        assert_eq!(live(&w), Some(true));
        w.registry.remove("s-live");
        assert_ne!(live(&w), Some(true), "a closed session is not live");
    }

    /// Prints the cost of 30 polls (one minute of a 2 s head) before and after caching.
    #[test]
    fn measure_two_thousand_sessions() {
        let w = world(2000);
        let t = std::time::Instant::now();
        for _ in 0..30 {
            w.registry.list();
        }
        let before = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..30 {
            w.roster.members(&w.key);
            w.roster.root(&w.key);
        }
        let after = t.elapsed();
        eprintln!(
            "roster polls x30: uncached (2 lists each would be double) {before:?}, cached {after:?}; store rows read: {} vs {}",
            30 * 2001 * 2,
            lists(&w) * 2001
        );
    }
}
