//! The tree, as the daemon holding it can see it - who is in a project's room: the project's
//! top-level sessions, their subagents at any depth, and the `system` agents that serve them. The
//! room cannot work this out (a subagent never connects), so the daemon that can sends the list.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use letibot_room::{Group, Member};
use letibot_sessionlog::registry::{Registry, SessionBrief};

/// Where a room's membership comes from. One implementation in the daemon (the registry); a
/// test stands in its own, which is what makes a link testable without a store.
pub trait RosterSource: Send + Sync {
    /// Every session in the project whose key is `project`, in the order the tree draws them.
    fn members(&self, project: &str) -> Vec<Member>;
    /// The folder of the project whose key is `project`, empty when unknown.
    fn root(&self, _project: &str) -> String {
        String::new()
    }
}

/// The daemon's own answer: the registry's briefs, filtered to one project and grouped the way
/// the tree groups them.
pub struct Roster {
    registry: Arc<Registry>,
    /// The project each workspace is in, asked of git once. A `git rev-parse` per session per
    /// second would be a process per row per frame, and a workspace's repository does not move
    /// while a daemon runs. `""` is cached too, so a folder outside any repository costs one call.
    projects: Mutex<HashMap<String, String>>,
    /// The listing and each project's answer, cut once per registry change. Every room link asks
    /// every second; a full-store listing per ask is the daemon's whole idle load.
    cache: Mutex<Option<Snapshot>>,
    /// How many times the store was listed, for the tests and the measurement.
    lists: std::sync::atomic::AtomicU64,
}

/// A listing is also dropped after this long, because another daemon writes the shared store and
/// the registry's change count cannot see it.
const SNAPSHOT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(10);

struct Snapshot {
    version: u64,
    at: std::time::Instant,
    briefs: Arc<Vec<SessionBrief>>,
    answers: HashMap<String, (Vec<Member>, String)>,
}

impl Roster {
    pub fn new(registry: Arc<Registry>) -> Arc<Roster> {
        Arc::new(Roster {
            registry,
            projects: Mutex::new(HashMap::new()),
            cache: Mutex::new(None),
            lists: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// How many full listings of the store this roster has made.
    pub fn lists(&self) -> u64 {
        self.lists.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The listing, fresh when the registry has changed or the snapshot is old. The cache lock is
    /// held across the rebuild so concurrent links wait for one listing instead of making many.
    fn with_snapshot<T>(&self, f: impl FnOnce(&mut Snapshot) -> T) -> T {
        let mut g = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let version = self.registry.roster_version();
        let stale = match g.as_ref() {
            Some(s) => s.version != version || s.at.elapsed() >= SNAPSHOT_MAX_AGE,
            None => true,
        };
        if stale {
            self.lists
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *g = Some(Snapshot {
                version,
                at: std::time::Instant::now(),
                briefs: Arc::new(self.registry.list()),
                answers: HashMap::new(),
            });
        }
        f(g.as_mut().expect("snapshot was just filled"))
    }

    fn rows_of(briefs: &[SessionBrief]) -> Vec<Row<'_>> {
        briefs
            .iter()
            .map(|b| Row {
                session: &b.session_id,
                title: &b.title,
                parent: b.parent_session_id.as_deref(),
                workspace: &b.wiring.workspace,
                origin: b.origin,
                live: b.live,
                moved_ms: b.moved_ms,
            })
            .collect()
    }

    fn answer(&self, project: &str) -> (Vec<Member>, String) {
        self.with_snapshot(|snap| {
            if let Some(found) = snap.answers.get(project) {
                return found.clone();
            }
            let now = letibot_sessionlog::registry::now_ms();
            let rows: Vec<Row<'_>> = Self::rows_of(&snap.briefs)
                .into_iter()
                .filter(|r| in_the_roster(r.live, r.moved_ms, now))
                .collect();
            let members = members_of(&rows, project, |w| self.project_of(w));
            let root = snap
                .briefs
                .iter()
                .filter(|b| b.parent_session_id.is_none())
                .map(|b| self.project_of(&b.wiring.workspace))
                .find(|root| !root.is_empty() && letibot_room::project_key(root) == project)
                .unwrap_or_default();
            snap.answers
                .insert(project.to_string(), (members.clone(), root.clone()));
            (members, root)
        })
    }

    /// The project root `workspace` belongs to - the repository's own folder, so a session in a
    /// worktree or a review clone hangs under the project it was cut from. A folder outside any
    /// repository is its own project; only a missing or empty workspace answers empty.
    pub fn project_of(&self, workspace: &str) -> String {
        if workspace.trim().is_empty() {
            return String::new();
        }
        if let Ok(cache) = self.projects.lock()
            && let Some(found) = cache.get(workspace)
        {
            return found.clone();
        }
        let path = std::path::Path::new(workspace);
        let mut found = crate::plugins::feed::repository_of(path);
        // A folder outside any repository is still the operator's project (a folder of several
        // repositories), so it keys a room of its own rather than dropping to the host room.
        if found.is_empty() && path.is_dir() {
            found = std::fs::canonicalize(path)
                .unwrap_or_else(|_| path.to_path_buf())
                .display()
                .to_string();
        }
        if let Ok(mut cache) = self.projects.lock() {
            cache.insert(workspace.to_string(), found.clone());
        }
        found
    }

    /// The project a session belongs to - the root of its chain's workspace, which is the
    /// operator's own rule for the tree: a session hangs under the project of the ROOT of its
    /// chain, because a child's workspace can be a review clone or a worktree.
    pub fn project_of_session(&self, rows: &[Row<'_>], id: &str) -> String {
        let mut at = id.to_string();
        for _ in 0..64 {
            let Some(row) = rows.iter().find(|r| r.session == at) else {
                break;
            };
            match row.parent {
                Some(parent) => at = parent.to_string(),
                None => return self.project_of(row.workspace),
            }
        }
        // A chain that loops or dangles still has a row: its own workspace is the honest answer.
        rows.iter()
            .find(|r| r.session == id)
            .map(|r| self.project_of(r.workspace))
            .unwrap_or_default()
    }
}

impl Roster {
    /// The room key a session joins: a queue reviewer's is the key its id carries, any other
    /// session's is its chain root's project, so a child or a clone under a temp dir is in its
    /// parent's room. `parent` and `workspace` stand in for a session the registry has not got yet.
    pub fn room_key_of(&self, id: &str, parent: Option<&str>, workspace: &str) -> String {
        if letibot_sessionlog::is_gatekeeper_session(id)
            && let Some(key) = id
                .rsplit('-')
                .next()
                .filter(|k| letibot_room::is_project_key(k))
        {
            return key.to_string();
        }
        let briefs = self.with_snapshot(|s| s.briefs.clone());
        let mut rows = Self::rows_of(&briefs);
        if !rows.iter().any(|r| r.session == id) {
            rows.push(Row {
                session: id,
                title: "",
                parent,
                workspace,
                origin: letibot_sessionlog::SessionOrigin::Operator,
                live: true,
                // A session with no row yet is here now, so its age is `live`'s to decide.
                moved_ms: 0,
            });
        }
        let root = self.project_of_session(&rows, id);
        if root.is_empty() {
            String::new()
        } else {
            letibot_room::project_key(&root)
        }
    }
}

impl RosterSource for Roster {
    fn root(&self, project: &str) -> String {
        self.answer(project).1
    }

    fn members(&self, project: &str) -> Vec<Member> {
        self.answer(project).0
    }
}

/// One session, as the roster needs it - the fields of a [`SessionBrief`] the tree is drawn
/// from, and nothing else: seven values a test can write down without a registry or a store.
#[derive(Debug, Clone, Copy)]
pub struct Row<'a> {
    pub session: &'a str,
    pub title: &'a str,
    pub parent: Option<&'a str>,
    pub workspace: &'a str,
    pub origin: letibot_sessionlog::SessionOrigin,
    pub live: bool,
    /// When this session last moved (its last transcript row's time), unix millis. Read by
    /// [`in_the_roster`] for a session this daemon does not hold.
    pub moved_ms: u64,
}

/// How long a stopped session stays in a room's roster after its last row. The roster is the box
/// as it is: a session down for a day is the session picker's, not the room's.
pub const STOPPED_AFTER_MS: u64 = 24 * 60 * 60 * 1000;

/// Whether a session belongs in a roster at `now_ms`. A live one always does; a stopped one while
/// it has moved within [`STOPPED_AFTER_MS`], so a row with no activity date is out. A session that
/// runs again is live again, and rejoins by itself.
pub fn in_the_roster(live: bool, moved_ms: u64, now_ms: u64) -> bool {
    live || moved_ms.saturating_add(STOPPED_AFTER_MS) > now_ms
}

/// The rows of one project, as the tree draws them - the pure half, so a test can pin the
/// grouping without a registry, a store or a git. `project_of` is the caller's, because it is the
/// one thing that has to ask git.
pub fn members_of(
    rows: &[Row<'_>],
    project: &str,
    project_of: impl Fn(&str) -> String,
) -> Vec<Member> {
    // `project` is the room's key, as the link holds it, not a path.
    let key = project;
    let mine: Vec<&Row<'_>> = rows
        .iter()
        .filter(|r| {
            // The ROOT of the chain decides, because a child's workspace can be a review clone
            // or a worktree - what says where it belongs is the tree it hangs from.
            let root = root_of(rows, r.session);
            let workspace = root
                .and_then(|root| rows.iter().find(|x| x.session == root))
                .map(|x| x.workspace)
                .unwrap_or(r.workspace);
            let theirs = project_of(workspace);
            if project.is_empty() {
                theirs.is_empty()
            } else {
                !theirs.is_empty() && letibot_room::project_key(&theirs) == key
            }
        })
        .collect();
    let mut out: Vec<Member> = mine
        .iter()
        .map(|r| Member {
            session: r.session.to_string(),
            label: label_of(r),
            handle: String::new(),
            group: group_of(&mine, r),
            // A parent this tree does not hold is no parent, exactly as `group_of` reads it: the
            // row is pushed at the top, and a consumer that drew its edge would draw one to
            // nothing. A bridge's session hangs off the seat's conversation, which is not a row.
            parent: r
                .parent
                .filter(|p| mine.iter().any(|x| x.session == *p))
                .map(str::to_string),
            depth: depth_of(&mine, r),
            live: r.live,
        })
        .collect();
    // Only a top-level session is addressed by name. A duplicate slug (two titles that differ only
    // in punctuation, from before names were unique) leaves the later one to its id. `m.parent` and
    // not `r.parent`: a parent this tree does not hold is no parent, and the row is at the top.
    let mut seen = std::collections::HashSet::new();
    for (m, r) in out.iter_mut().zip(&mine) {
        if m.group != Group::Top || m.parent.is_some() {
            continue;
        }
        let slug = letibot_tokencore::store::slug_of(r.title);
        if letibot_room::is_member_handle(&slug) && seen.insert(slug.clone()) {
            m.handle = slug;
        }
    }
    letibot_room::tree_order(&mut out);
    out
}

/// The session at the top of this one's chain, or `None` for a chain that dangles.
fn root_of(rows: &[Row<'_>], id: &str) -> Option<String> {
    let mut at = id.to_string();
    for _ in 0..64 {
        let row = rows.iter().find(|r| r.session == at)?;
        match row.parent {
            Some(parent) => at = parent.to_string(),
            None => return Some(at),
        }
    }
    None
}

/// How far under the project's top level a session sits - 0 for a top-level session, 1 for its
/// child, 2 for its child's child. A parent no row in the tree answers to is no parent: the chain
/// ends there, so the row is the top of it.
fn depth_of(rows: &[&Row<'_>], row: &Row<'_>) -> u32 {
    let mut depth = 0u32;
    let mut at = row.parent;
    while let Some(parent) = at.filter(|p| rows.iter().any(|r| r.session == *p)) {
        depth = depth.saturating_add(1);
        at = rows
            .iter()
            .find(|r| r.session == parent)
            .and_then(|r| r.parent);
        if depth > 64 {
            break;
        }
    }
    depth
}

/// Which group a row is in - its own marks first, then its chain's. The order is
/// `App::system_kind`'s, and it matters: the review queue's own session is a gatekeeper and not
/// a reviewer, and everything hanging from it - a review of a review - is a reviewer.
fn group_of(rows: &[&Row<'_>], row: &Row<'_>) -> Group {
    let mut at = row.session.to_string();
    for _ in 0..64 {
        let Some(here) = rows.iter().find(|r| r.session == at) else {
            break;
        };
        let me = here.session == row.session;
        if letibot_sessionlog::is_gatekeeper_session(here.session) {
            return if me {
                Group::Gatekeeper
            } else {
                Group::Reviewer
            };
        }
        if here.origin == letibot_sessionlog::SessionOrigin::Queue {
            return if me && here.parent.is_none() {
                Group::Gatekeeper
            } else {
                Group::Reviewer
            };
        }
        // A brief carries no seat, so a reviewer is known by the brief its title was cut from.
        if here
            .title
            .starts_with(letibot_sessionlog::GATEKEEPER_TITLE_PREFIX)
        {
            return Group::Reviewer;
        }
        if here
            .title
            .starts_with(letibot_sessionlog::NOTES_KEEPER_TITLE_PREFIX)
        {
            return Group::Keeper;
        }
        match here.parent {
            Some(parent) => at = parent.to_string(),
            None => break,
        }
    }
    // A parent no row in this tree answers to is not a parent. A session a bridge started hangs
    // off the SEAT's own conversation (`cc-<id>`), which is not a session at all; drawn as a child
    // of a row nobody has, the room refused its id as an addressee (`is_known` reads top-level
    // members only) while the picker drew it at the top. It is at the top: nothing holds it.
    if row
        .parent
        .is_some_and(|p| rows.iter().any(|r| r.session == p))
    {
        Group::Sub
    } else {
        Group::Top
    }
}

/// What the room writes for a member: the session's title, else its folder and a short id, so
/// an untitled session still says which project it works in.
fn label_of(row: &Row<'_>) -> String {
    let title = row.title.trim();
    if !title.is_empty() {
        return title.to_string();
    }
    let folder = std::path::Path::new(row.workspace.trim_end_matches('/'))
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let short = letibot_sessionlog::registry::short_id(row.session);
    if folder.is_empty() {
        short
    } else {
        format!("{folder} {short}")
    }
}

#[cfg(test)]
mod tests;
