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
    /// This session, and the Claude/MCP seat it hangs from when it hangs from one - set by the daemon
    /// that opened it, so the room it is in holds it even in the seconds before the seat's own
    /// `starter` write lands on the store's row.
    own: Mutex<Option<(String, Option<String>)>>,
}

/// A listing is also dropped after this long, because another daemon writes the shared store and
/// the registry's change count cannot see it.
const SNAPSHOT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(10);

struct Snapshot {
    version: u64,
    at: std::time::Instant,
    briefs: Arc<Vec<SessionBrief>>,
    /// `(session, the seat that started it)`, read with the listing: a seat's subtree is worked out
    /// from it, and it is one read per rebuild rather than one per row.
    starters: HashMap<String, String>,
    answers: HashMap<String, (Vec<Member>, String)>,
}

impl Roster {
    pub fn new(registry: Arc<Registry>) -> Arc<Roster> {
        Arc::new(Roster {
            registry,
            projects: Mutex::new(HashMap::new()),
            cache: Mutex::new(None),
            lists: std::sync::atomic::AtomicU64::new(0),
            own: Mutex::new(None),
        })
    }

    /// Say which session this roster belongs to and which seat it hangs from, if any. Chained by the
    /// open, before the roster is handed to a link as a [`RosterSource`].
    pub fn knowing(&self, me: &str, seat: Option<&str>) -> &Self {
        *self.own.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((me.to_string(), seat.map(str::to_string)));
        self
    }

    fn own(&self) -> Option<(String, Option<String>)> {
        self.own.lock().unwrap_or_else(|e| e.into_inner()).clone()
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
                starters: self.registry.starters().into_iter().collect(),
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
        // The snapshot is taken HERE, on the first ask for a room's members - the link's, once this
        // session is in a room - and never in `Harness::open`, which asks only `seat_of` and
        // `room_key_of` and answers those from the store's index (`chain_of`).
        self.with_snapshot(|snap| {
            if let Some(found) = snap.answers.get(project) {
                return found.clone();
            }
            let now = letibot_sessionlog::registry::now_ms();
            let rows: Vec<Row<'_>> = Self::rows_of(&snap.briefs)
                .into_iter()
                .filter(|r| in_the_roster(r.live, r.moved_ms, now))
                .collect();
            // A room whose key is a SEAT's is that seat's subtree, and its membership is the tree the
            // seat started rather than any folder's. The own row is held aside because a session
            // opened ages before its seat's `starter` reaches the store is still in its own room.
            let own = self.own();
            let (members, root) =
                match subtree_starter(&rows, &snap.starters, own.as_ref(), project) {
                    Some(starter) => (
                        subtree_members_of(&rows, &snap.starters, &starter, own.as_ref()),
                        // No folder: a subtree is one seat's work, and naming its root would put a
                        // project's label on a room that is not the project's.
                        String::new(),
                    ),
                    None => {
                        let root = snap
                            .briefs
                            .iter()
                            .filter(|b| b.parent_session_id.is_none())
                            .map(|b| self.project_of(&b.wiring.workspace))
                            .find(|root| {
                                !root.is_empty() && letibot_room::project_key(root) == project
                            })
                            .unwrap_or_default();
                        (members_of(&rows, project, |w| self.project_of(w)), root)
                    }
                };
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
    /// This session's own CHAIN, from the store's index: [`Registry::brief`] is one `lookup` per
    /// hop, so a session's parent edge costs a row per level and never a listing of the store.
    ///
    /// The open asks [`Self::seat_of`] and [`Self::room_key_of`] BEFORE it knows whether a session
    /// joins a room at all, and those two used to take the whole snapshot for it - a scan of every
    /// session on the box, on every open, for one session's ancestry (R538: the operator's decision
    /// is that the snapshot is taken lazily, on first ROOM use). A brief answers from the live row
    /// even when the store has none yet, which is the session that has just opened.
    fn chain_of(&self, id: &str) -> Vec<SessionBrief> {
        // The same bound `project_of_session` walks with: a chain that loops is not a chain.
        const HOPS: usize = 64;
        let mut chain = Vec::new();
        let mut at = Some(id.to_string());
        for _ in 0..HOPS {
            let Some(who) = at.take() else { break };
            let Some(brief) = self.registry.brief(&who) else {
                break;
            };
            at = brief.parent_session_id.clone();
            chain.push(brief);
        }
        chain
    }

    /// The room key a session joins. A queue reviewer's is the key its id carries; a session started
    /// from a Claude/MCP seat - a parent edge that names no session row - is in that seat's SUBTREE
    /// room; any other session's is its chain root's project, so a child or a clone under a temp dir
    /// is in its parent's room. `parent`, `seat` and `workspace` stand in for a session the registry
    /// has not got yet, `seat` being the `--parent-seat` a daemon was started with.
    pub fn room_key_of(
        &self,
        id: &str,
        parent: Option<&str>,
        seat: Option<&str>,
        workspace: &str,
    ) -> String {
        if letibot_sessionlog::is_gatekeeper_session(id)
            && let Some(key) = id
                .rsplit('-')
                .next()
                .filter(|k| letibot_room::is_project_key(k))
        {
            return key.to_string();
        }
        let briefs = self.chain_of(id);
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
        // The parent edge decides when there is one: a subagent's parent is a session, and a session
        // a bridge started hangs off the seat's local half, which is no session at all. `seat` is
        // only asked when the edge says nothing - and never for a child, because every session a
        // bridge-started daemon opens inherits that daemon's `--parent-seat`.
        let starter = match parent.filter(|p| !p.trim().is_empty()) {
            Some(_) => {
                let starters: HashMap<String, String> =
                    self.registry.starters().into_iter().collect();
                starter_of_row(&rows, &starters, id)
            }
            None => seat
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let starters: HashMap<String, String> =
                        self.registry.starters().into_iter().collect();
                    starter_of_row(&rows, &starters, id)
                }),
        };
        if let Some(starter) = starter {
            return letibot_room::subtree_key(&starter);
        }
        let root = self.project_of_session(&rows, id);
        if root.is_empty() {
            String::new()
        } else {
            letibot_room::project_key(&root)
        }
    }

    /// The Claude/MCP seat this session's room hangs from, or `None` for one that hangs from a
    /// session (a subagent) or from nothing. The same answer [`Roster::room_key_of`] derives its key
    /// from, asked by the open for the two things the link needs besides the key: whether this
    /// session joins a room at all, and which seat to ask in as a guest.
    pub fn seat_of(&self, id: &str, parent: Option<&str>, seat: Option<&str>) -> Option<String> {
        if let Some(parent) = parent.filter(|p| !p.trim().is_empty()) {
            return is_seat(parent).then(|| parent.to_string());
        }
        seat.filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                let briefs = self.chain_of(id);
                let rows = Self::rows_of(&briefs);
                let starters: HashMap<String, String> =
                    self.registry.starters().into_iter().collect();
                starter_of_row(&rows, &starters, id)
            })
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
    arranged(rows, &mine)
}

/// Whether `name` is a Claude/MCP seat's identity rather than a session's: the local half of a seat
/// id (`cc-<conversation>`, which is what a bridge writes as a session's parent), a full seat id
/// whose local half is one, or the `cc@<folder>:<name>` handle an older `--parent-seat` carried. A
/// session id, a gatekeeper's and anything else answer no: only a seat has a subtree room.
pub fn is_seat(name: &str) -> bool {
    let name = name.trim();
    if let Some(id) = letibot_room::SeatId::parse(name) {
        return id.local().starts_with("cc-");
    }
    name.starts_with("cc-") || name.starts_with("cc@")
}

/// The seat a session's whole chain hangs from, or `None` when it hangs from a session or from
/// nothing. The top of the chain is walked first, and two facts can say which seat it is: the
/// store's `starter` for that row (what a bridge or a daemon wrote down), or - before that write
/// lands - a parent edge that names no session at all.
pub fn starter_of_row(
    rows: &[Row<'_>],
    starters: &HashMap<String, String>,
    id: &str,
) -> Option<String> {
    let mut at = id.to_string();
    for _ in 0..64 {
        let row = rows.iter().find(|r| r.session == at)?;
        match row.parent {
            // A parent the tree holds is a session: nothing under a subagent is a seat's subtree.
            Some(parent) if rows.iter().any(|r| r.session == parent) => at = parent.to_string(),
            // A parent that names no row is the seat, when it is one.
            Some(parent) => return is_seat(parent).then(|| parent.to_string()),
            None => {
                return starters.get(row.session).filter(|s| is_seat(s)).cloned();
            }
        }
    }
    None
}

/// The seat whose subtree room `key` is, judged against the tree and the starters - and against the
/// session asking, which knows its own seat before the store does.
fn subtree_starter(
    rows: &[Row<'_>],
    starters: &HashMap<String, String>,
    own: Option<&(String, Option<String>)>,
    key: &str,
) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    if let Some((_, Some(seat))) = own
        && is_seat(seat)
        && letibot_room::subtree_key(seat) == key
    {
        return Some(seat.clone());
    }
    rows.iter().find_map(|r| {
        starter_of_row(rows, starters, r.session)
            .filter(|seat| letibot_room::subtree_key(seat) == key)
    })
}

/// The members of a SEAT's subtree room: every session the seat started, at any depth, and their
/// subagents - the tree hangs off the seat rather than off a folder, so a seat's sessions in two
/// worktrees are one room. `own` is the session asking, added when the store has not recorded its
/// seat yet: a room must hold the session that is in it.
pub fn subtree_members_of(
    rows: &[Row<'_>],
    starters: &HashMap<String, String>,
    starter: &str,
    own: Option<&(String, Option<String>)>,
) -> Vec<Member> {
    let mine: Vec<&Row<'_>> = rows
        .iter()
        .filter(|r| starter_of_row(rows, starters, r.session).as_deref() == Some(starter))
        .collect();
    let mut out = arranged(rows, &mine);
    if let Some((me, Some(seat))) = own
        && is_seat(seat)
        && letibot_room::subtree_key(seat) == letibot_room::subtree_key(starter)
        && !out.iter().any(|m| m.session == me.as_str())
        && !rows.iter().any(|r| r.session == me.as_str())
    {
        // A session that is in the room and has no row in this listing yet: it is not a name
        // anybody can reach through this roster, and it is a member all the same.
        out.push(Member {
            session: me.clone(),
            label: String::new(),
            handle: String::new(),
            group: Group::Top,
            parent: None,
            depth: 0,
            live: true,
        });
    }
    letibot_room::tree_order(&mut out);
    out
}

/// The rows of one room, drawn: the groups, the handles, the parents that only count when this tree
/// holds them, and the tree's own order.
fn arranged(_rows: &[Row<'_>], mine: &[&Row<'_>]) -> Vec<Member> {
    let mut out: Vec<Member> = mine
        .iter()
        .map(|r| Member {
            session: r.session.to_string(),
            label: label_of(r),
            handle: String::new(),
            group: group_of(mine, r),
            // A parent this tree does not hold is no parent, exactly as `group_of` reads it: the
            // row is pushed at the top, and a consumer that drew its edge would draw one to
            // nothing. A bridge's session hangs off the seat's conversation, which is not a row.
            parent: r
                .parent
                .filter(|p| mine.iter().any(|x| x.session == *p))
                .map(str::to_string),
            depth: depth_of(mine, r),
            live: r.live,
        })
        .collect();
    // Only a top-level session is addressed by name. A duplicate slug (two titles that differ only
    // in punctuation, from before names were unique) leaves the later one to its id. `m.parent` and
    // not `r.parent`: a parent this tree does not hold is no parent, and the row is at the top.
    let mut seen = std::collections::HashSet::new();
    for (m, r) in out.iter_mut().zip(mine) {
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
