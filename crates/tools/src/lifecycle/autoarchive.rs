//! Sessions put out of sight once their work is over. Archive only hides. One rule set serves
//! the daemon's sweep (facts newer than the daemon) and the backfill
//! (`letibot gc --archive-settled`, every fact, listed before it acts).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use letibot_tokencore::store::{
    OwnerKind, OwnerRow, OwnerState, QueueTransition, ReviewRow, ReviewState, SessionStub, Store,
    SubagentRun, TodoNeed, operator_asks,
};

/// A reviewer with no verdict, no successor and a row that moved on is only judged abandoned
/// after this long, so the moment between its start and the queue naming it is never read as one.
pub const ORPHAN_GRACE_MS: i64 = 10 * 60 * 1000;

/// A legacy row with no owner row is idle once it has gone this long without a row written.
pub const LEGACY_IDLE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// An ask that has held an otherwise settled session this long is expired to the operator, not
/// dropped: the question stays on the board with the expiry written on it.
pub const ASK_STALE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// How many older settled rows one daemon pass backfills, so a reboot never leaves a backlog.
pub const BACKFILL_BATCH: usize = 200;

/// Why a session's work is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// A review queue reviewer whose verdict the queue took.
    VerdictDelivered,
    /// A `--prompt` run's session, once nothing holds it open.
    OneShotEnded,
    /// A subagent whose answer reached its parent.
    ResultCollected,
    /// A package whose work is on its target.
    Landed(Option<String>),
    /// A package settled without landing.
    Abandoned,
    /// A reviewer replaced by a later one on the same row.
    Superseded(String),
    /// A reviewer whose row moved on with no verdict from it and nobody after it.
    ReviewAbandoned,
    /// A package whose worktree is no longer on this disk: there is nothing left to reopen.
    WorktreeGone,
    /// A row from before the owner table, whose parent is over or whose own folder is old.
    LegacyNoOwner,
    /// An owner row whose compute ended (`closed`).
    OwnerClosed,
    /// An owner row whose work is over (`settled`).
    OwnerSettled,
    /// An owner row whose records are all that is left (`swept`).
    OwnerSwept,
}

impl Settled {
    /// Whether the session is done for good. An owner the reaper closed for being idle is archived
    /// too, and a message still reopens it.
    pub fn ends_the_session(&self) -> bool {
        !matches!(self, Settled::OwnerClosed)
    }

    /// The `archived_reason` it is written with.
    pub fn reason(&self) -> String {
        match self {
            Settled::VerdictDelivered => "verdict delivered".into(),
            Settled::OneShotEnded => "one-shot ended".into(),
            Settled::ResultCollected => "result collected".into(),
            Settled::Landed(Some(sha)) => format!("landed {}", super::worktree::short(sha)),
            Settled::Landed(None) => "landed".into(),
            Settled::Abandoned => "abandoned".into(),
            Settled::Superseded(by) => format!("superseded by {by}"),
            Settled::ReviewAbandoned => "review abandoned".into(),
            Settled::WorktreeGone => "worktree gone".into(),
            Settled::LegacyNoOwner => "legacy, no owner row".into(),
            Settled::OwnerClosed => "owner closed".into(),
            Settled::OwnerSettled => "owner settled".into(),
            Settled::OwnerSwept => "owner swept".into(),
        }
    }
}

/// One session the rules picked, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub id: String,
    pub rule: Settled,
    /// When the fact the rule read happened, unix ms.
    pub at_ms: i64,
    /// Why it was left in the list, when it was.
    pub refused: Option<String>,
    /// Written: false on a dry run, on a refusal and on a failed write.
    pub archived: bool,
    /// The questions a stale ask held it with, expired so the row could be archived. Empty when
    /// the session was not held by an ask, or when the ask is not stale yet.
    pub expired_asks: Vec<String>,
}

impl Decision {
    /// One line for a listing.
    pub fn line(&self) -> String {
        let reason = self.rule.reason();
        let expired = match self.expired_asks.is_empty() {
            true => String::new(),
            false => format!(
                "; expired ask(s): {}",
                self.expired_asks
                    .iter()
                    .map(|q| format!("\"{}\"", q.trim()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        match (&self.refused, self.archived) {
            (Some(why), _) => format!("{}  kept ({reason}): {why}{expired}", self.id),
            (None, true) => format!("{}  archived: {reason}{expired}", self.id),
            (None, false) => format!("{}  would archive: {reason}{expired}", self.id),
        }
    }
}

/// The daemon's own reading of a session it serves: `None` when it does not hold it,
/// `Some(None)` when it holds it idle, `Some(Some(why))` when a head, a turn or a card holds it.
pub type LiveFn<'a> = &'a dyn Fn(&str) -> Option<Option<String>>;

/// The write, by whoever owns the session's roster. `None` to [`sweep`] is a dry run.
pub type ActFn<'a> = &'a dyn Fn(&str, &str) -> Result<(), String>;

/// Where a writer claim is judged from: this box, this process and its `/proc`.
#[derive(Debug, Clone)]
pub struct Here {
    pub host: String,
    pub pid: u32,
    pub proc_root: PathBuf,
    /// `$XDG_RUNTIME_DIR/letibot`: a folder's daemon record is `<key>.json` in it. A legacy row
    /// whose folder still has a live record and socket is a session a daemon serves.
    pub rundir: PathBuf,
}

impl Here {
    pub fn this_process() -> Here {
        Here {
            host: super::box_id(),
            pid: std::process::id(),
            proc_root: PathBuf::from("/proc"),
            rundir: super::rundir(),
        }
    }
}

/// Which facts a sweep looks at, and how many it may take.
struct Window {
    since_ms: i64,
    before_ms: Option<i64>,
    limit: Option<usize>,
}

/// What the rules read, gathered once per sweep.
struct Facts {
    owners: HashMap<String, OwnerRow>,
    reviews: HashMap<String, ReviewRow>,
    transitions: HashMap<String, Vec<QueueTransition>>,
    runs: HashMap<String, SubagentRun>,
    /// Every session id the store knows, and whether it is archived: a legacy child's parent is
    /// over when its row is archived or gone.
    archived: HashMap<String, bool>,
    /// The canonical folders a live daemon record and socket name.
    live_daemons: HashSet<PathBuf>,
    /// The last row written per session, for the legacy top-level idle rule.
    activity: HashMap<String, i64>,
}

/// The rule that applies to `s`, if any, with when its fact happened.
fn rule_for(s: &SessionStub, f: &Facts, now_ms: i64) -> Option<(Settled, i64)> {
    if is_reviewer(s)
        && let Some(found) = reviewer_rule(s, f, now_ms)
    {
        return Some(found);
    }
    if s.origin
        .as_deref()
        .is_some_and(|o| o == "one_shot" || o == "one-shot")
    {
        return Some((Settled::OneShotEnded, s.created_ms));
    }
    if s.parent_id.is_some()
        && let Some(run) = f.runs.get(&s.id)
        && run.delivered
        && run.state != "running"
    {
        return Some((Settled::ResultCollected, run.updated_ms as i64));
    }
    if let Some(o) = f.owners.get(&s.id) {
        // The operator's own interactive session is never a rule's, whatever its owner row says.
        if operators_own(s, Some(o)) {
            return None;
        }
        if o.kind == OwnerKind::Package
            && matches!(o.state, OwnerState::Settled | OwnerState::Swept)
        {
            let at = o.settled_ms.unwrap_or(o.created_ms);
            return Some(match &o.landed_sha {
                Some(sha) => (Settled::Landed(Some(sha.clone())), at),
                None => (Settled::Abandoned, at),
            });
        }
        // A closed or settled owner row is a session whose work is over. The package arm above
        // keeps its landed/abandoned words; every other kind says what its owner state is.
        match o.state {
            OwnerState::Closed => {
                return Some((Settled::OwnerClosed, o.closed_ms.unwrap_or(o.created_ms)));
            }
            OwnerState::Settled => {
                return Some((Settled::OwnerSettled, o.settled_ms.unwrap_or(o.created_ms)));
            }
            OwnerState::Swept => {
                return Some((Settled::OwnerSwept, o.settled_ms.unwrap_or(o.created_ms)));
            }
            _ => {}
        }
    }
    // A worktree that is gone: nothing on this box can open it again, and no owner row is needed -
    // an old package predates the origin column and its row, so the tree it was opened in is the
    // only fact left. Every worktree shape counts (`is_worktree_path`), a Claude Code one included.
    // A gone folder that is NOT a worktree is never one of these: it may be a conversation somebody
    // moved off this disk, and hiding that is not a rule's to do. The disappearance has no
    // timestamp, so the session's own start stands for it.
    if !Path::new(&s.workspace_root).exists()
        && super::worktree::is_worktree_path(&s.workspace_root)
    {
        return Some((Settled::WorktreeGone, s.created_ms));
    }
    if let Some(found) = legacy_rule(s, f, now_ms) {
        return Some(found);
    }
    None
}

/// A row from before the owner table: no owner row, no live daemon, and either a child whose
/// parent is archived, closed or gone, or a top-level non-interactive session idle for 7 days.
/// The operator's own interactive session is never picked (see [`operators_own`]).
fn legacy_rule(s: &SessionStub, f: &Facts, now_ms: i64) -> Option<(Settled, i64)> {
    if is_reviewer(s) || f.owners.contains_key(&s.id) {
        return None;
    }
    if daemon_live(&s.workspace_root, &f.live_daemons) {
        return None;
    }
    if let Some(parent) = s.parent_id.as_deref() {
        let parent_over = match f.archived.get(parent) {
            // A parent row that is gone is a tree nobody can reopen.
            None => true,
            Some(archived) => {
                *archived
                    || f.owners.get(parent).is_some_and(|o| {
                        matches!(
                            o.state,
                            OwnerState::Closed | OwnerState::Settled | OwnerState::Swept
                        )
                    })
            }
        };
        return parent_over.then_some((Settled::LegacyNoOwner, s.created_ms));
    }
    let gone_worktree = !Path::new(&s.workspace_root).exists()
        && super::worktree::is_worktree_path(&s.workspace_root);
    let non_interactive = matches!(
        s.role.as_deref(),
        Some("leticode" | "orchestrator" | "coder")
    ) || matches!(s.origin.as_deref(), Some("package" | "queue"));
    if !(non_interactive || gone_worktree) || operators_own(s, None) {
        return None;
    }
    let at = f.activity.get(&s.id).copied().unwrap_or(s.created_ms);
    (now_ms.saturating_sub(at) > LEGACY_IDLE_MS).then_some((Settled::LegacyNoOwner, at))
}

/// Does a live daemon record name this folder? A record whose socket exists or whose pid is alive
/// is a daemon that is running; a record whose socket is gone and pid dead is not.
fn daemon_live(workspace: &str, live: &HashSet<PathBuf>) -> bool {
    let p = std::fs::canonicalize(workspace).unwrap_or_else(|_| PathBuf::from(workspace));
    live.contains(&p)
}

/// The canonical folders a live daemon record and socket name, read once per sweep.
fn live_daemon_folders(here: &Here) -> HashSet<PathBuf> {
    let mut out = HashSet::new();
    for (_, workspace, pid, socket) in super::daemon_records_in(&here.rundir) {
        let socket_live = !socket.is_empty() && Path::new(&socket).exists();
        let pid_live = pid.is_some_and(|p| crate::firecode::held::alive(&here.proc_root, p));
        if socket_live || pid_live {
            let p = std::fs::canonicalize(&workspace).unwrap_or_else(|_| PathBuf::from(workspace));
            out.insert(p);
        }
    }
    out
}

/// A child of the review queue's session. A `claude -p` reviewer (the daemon's
/// `mergequeue::review::claude`) is a PROCESS and has no session row at all, so there is nothing
/// here to archive: the rules are about the session list, and a run that never enters it cannot be
/// in it.
fn is_reviewer(s: &SessionStub) -> bool {
    s.parent_id
        .as_deref()
        .is_some_and(|p| p.starts_with("s-gatekeeper-"))
}

/// The review row a reviewer's tree names: `<clones>/review-<row>-<pid>-<n>`.
pub fn review_row_of_tree(workspace: &str) -> Option<String> {
    let name = Path::new(workspace).file_name()?.to_str()?;
    let rest = name.strip_prefix("review-")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut fields = rest.rsplitn(3, '-');
    let n = fields.next().unwrap_or_default();
    let pid = fields.next().unwrap_or_default();
    match fields.next() {
        Some(id) if !id.is_empty() && digits(pid) && digits(n) => Some(id.to_string()),
        _ => Some(rest.to_string()),
    }
}

/// The handle a `reviewer <handle> started on <sha>` move names.
fn started_handle(t: &QueueTransition) -> Option<&str> {
    if t.to_state != "reviewing" {
        return None;
    }
    let rest = t.why.strip_prefix("reviewer ")?;
    let (handle, tail) = rest.split_once(' ')?;
    tail.starts_with("started on ").then_some(handle)
}

fn reviewer_row<'a>(s: &SessionStub, f: &'a Facts) -> Option<&'a ReviewRow> {
    if let Some(id) = review_row_of_tree(&s.workspace_root)
        && let Some(r) = f.reviews.get(&id)
    {
        return Some(r);
    }
    let by = format!("reviewer:{}", s.id);
    f.reviews.values().find(|r| {
        r.reviewer.as_deref() == Some(s.id.as_str()) || r.verdict_by.as_deref() == Some(&by)
    })
}

fn reviewer_rule(s: &SessionStub, f: &Facts, now_ms: i64) -> Option<(Settled, i64)> {
    let r = reviewer_row(s, f)?;
    let by = format!("reviewer:{}", s.id);
    let moves = f.transitions.get(&r.id).map(Vec::as_slice).unwrap_or(&[]);
    if let Some(t) = moves.iter().find(|t| t.by == by) {
        return Some((Settled::VerdictDelivered, t.at_ms as i64));
    }
    if r.verdict_by.as_deref() == Some(&by) {
        return Some((Settled::VerdictDelivered, r.state_ms as i64));
    }
    // The next reviewer started after this one's own start, or after its birth when the queue
    // never recorded one (a start that lost the race with a hold).
    let own = moves
        .iter()
        .position(|t| started_handle(t) == Some(s.id.as_str()));
    let successor = moves
        .iter()
        .enumerate()
        .filter(|(i, t)| match own {
            Some(o) => *i > o,
            None => t.at_ms as i64 >= s.created_ms,
        })
        .find_map(|(_, t)| {
            let h = started_handle(t)?;
            (h != s.id).then(|| (h.to_string(), t.at_ms as i64))
        });
    if let Some((next, at)) = successor {
        return Some((Settled::Superseded(next), at));
    }
    // A row still reviewing with no reviewer named may be about to name this one.
    let still_ours =
        r.state == ReviewState::Reviewing && r.reviewer.as_deref().is_none_or(|h| h == s.id);
    if !still_ours && now_ms.saturating_sub(s.created_ms) >= ORPHAN_GRACE_MS {
        return Some((Settled::ReviewAbandoned, r.state_ms as i64));
    }
    None
}

/// The operator's own conversations are never archived by a rule: a top-level session nothing
/// automatic opened. A row that RECORDED `operator` is theirs whatever its folder is; a row that
/// recorded nothing is theirs unless it sits in a package's worktree - a package's session from
/// before the origin column has no other mark, and is not a conversation anybody continues.
fn operators_own(s: &SessionStub, owner: Option<&OwnerRow>) -> bool {
    let automatic_owner = owner.is_some_and(|o| o.kind != OwnerKind::Session);
    let theirs = match s.origin.as_deref().filter(|o| !o.is_empty()) {
        Some(origin) => origin == "operator",
        None => !super::worktree::is_package_worktree(&s.workspace_root),
    };
    s.parent_id.is_none() && theirs && !automatic_owner
}

/// The project files beside a store's file. The store itself is read too, for its own tables.
fn project_stores(store: &Store) -> Vec<Store> {
    let mut out = Vec::new();
    let Some(dir) = store.path().and_then(Path::parent) else {
        return out;
    };
    let projects = dir.join(letibot_tokencore::store::split::PROJECTS_DIR);
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return out;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "db"))
        .collect();
    files.sort();
    for f in files {
        if let Ok(s) = Store::open_reader(&f) {
            out.push(s);
        }
    }
    out
}

/// Sessions with an open job and sessions with an open board ask, in every project file.
struct Holds {
    jobs: HashSet<String>,
    asks: HashMap<String, Vec<String>>,
}

fn holds(store: &Store, others: &[Store]) -> Holds {
    let mut h = Holds {
        jobs: HashSet::new(),
        asks: HashMap::new(),
    };
    for s in std::iter::once(store).chain(others.iter()) {
        for p in s.open_processes().unwrap_or_default() {
            if p.state.is_open() {
                h.jobs.insert(p.session.clone());
            }
        }
        for id in s
            .sessions_waiting_on_operator()
            .unwrap_or_default()
            .into_keys()
        {
            if let Ok(todos) = s.todos(&id) {
                let questions: Vec<String> = operator_asks(&todos)
                    .into_iter()
                    .map(|(_, q, _)| q.trim().to_string())
                    .filter(|q| !q.is_empty())
                    .collect();
                if !questions.is_empty() {
                    let entry = h.asks.entry(id).or_default();
                    for q in questions {
                        if !entry.contains(&q) {
                            entry.push(q);
                        }
                    }
                }
            }
        }
    }
    h
}

/// Why `s` must stay in the list now, or `None` when nothing holds it.
fn refusal(
    store: &Store,
    s: &SessionStub,
    owner: Option<&OwnerRow>,
    holds: &Holds,
    here: &Here,
    live: LiveFn<'_>,
    rule: &Settled,
) -> Option<String> {
    // A gone package worktree has nothing left to reopen, and the rule proved it is one by the
    // folder alone - so the owner's mark is not a shield there. The operator's ruling: a package
    // session an older build saved as `operator` is hidden with the rest, and hiding is undoable.
    if !matches!(rule, Settled::WorktreeGone) && operators_own(s, owner) {
        return Some("the operator's own session".into());
    }
    let mine = match live(&s.id) {
        Some(Some(why)) => return Some(why),
        Some(None) => true,
        None => false,
    };
    if let Ok(Some(w)) = store.session_writer(&s.id) {
        let ours = w.host == here.host && w.pid == here.pid;
        if ours && !mine {
            return Some("held open by this process".into());
        }
        if !ours && w.host != here.host {
            return Some(format!("held open on {}", w.host));
        }
        if !ours && crate::firecode::held::alive(&here.proc_root, w.pid) {
            return Some(format!("held open by pid {}", w.pid));
        }
    }
    if holds.jobs.contains(&s.id) {
        return Some("a job is open".into());
    }
    if holds.asks.contains_key(&s.id) {
        return Some("an ask is open".into());
    }
    None
}

/// Every unarchived session a rule settles with a fact at or after `since_ms`, judged against
/// the guards, and written through `act` (none: a dry run). Each id is decided once.
pub fn sweep(
    store: &Store,
    here: &Here,
    live: LiveFn<'_>,
    since_ms: i64,
    now_ms: i64,
    act: Option<ActFn<'_>>,
) -> Vec<Decision> {
    let Ok(stubs) = store.unarchived_stubs() else {
        return Vec::new();
    };
    decide(
        store,
        here,
        live,
        &stubs,
        Window {
            since_ms,
            before_ms: None,
            limit: None,
        },
        now_ms,
        act,
    )
}

/// The daemon's bounded backfill: settled rows whose fact happened before `before_ms`, oldest
/// first, at most `limit` of them chosen for the archive in one pass. Refused rows do not use a
/// place, so a held session cannot stall the backlog behind it.
pub fn backfill(
    store: &Store,
    here: &Here,
    live: LiveFn<'_>,
    before_ms: i64,
    now_ms: i64,
    act: Option<ActFn<'_>>,
    limit: usize,
) -> Vec<Decision> {
    let Ok(stubs) = store.unarchived_stubs() else {
        return Vec::new();
    };
    decide(
        store,
        here,
        live,
        &stubs,
        Window {
            since_ms: 0,
            before_ms: Some(before_ms),
            limit: Some(limit),
        },
        now_ms,
        act,
    )
}

/// [`sweep`] for one session, as a terminal event calls it.
pub fn settle_one(
    store: &Store,
    here: &Here,
    live: LiveFn<'_>,
    id: &str,
    now_ms: i64,
    act: Option<ActFn<'_>>,
) -> Option<Decision> {
    let stubs: Vec<SessionStub> = store
        .unarchived_stubs()
        .ok()?
        .into_iter()
        .filter(|s| s.id == id)
        .collect();
    decide(
        store,
        here,
        live,
        &stubs,
        Window {
            since_ms: 0,
            before_ms: None,
            limit: None,
        },
        now_ms,
        act,
    )
    .into_iter()
    .next()
}

fn decide(
    store: &Store,
    here: &Here,
    live: LiveFn<'_>,
    stubs: &[SessionStub],
    window: Window,
    now_ms: i64,
    act: Option<ActFn<'_>>,
) -> Vec<Decision> {
    let Window {
        since_ms,
        before_ms,
        limit,
    } = window;
    let reviews: HashMap<String, ReviewRow> = store
        .review_rows(None)
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let owners: HashMap<String, OwnerRow> = store
        .owners()
        .unwrap_or_default()
        .into_iter()
        .map(|o| (o.id.clone(), o))
        .collect();
    let others = project_stores(store);
    let mut runs: HashMap<String, SubagentRun> = HashMap::new();
    let has_children = stubs.iter().any(|s| s.parent_id.is_some());
    if has_children {
        for s in std::iter::once(store).chain(others.iter()) {
            for r in s.subagent_runs().unwrap_or_default() {
                runs.insert(r.child_id.clone(), r);
            }
        }
    }
    let live_daemons = live_daemon_folders(here);
    let archived = store.session_archive_flags().unwrap_or_default();
    let mut f = Facts {
        owners,
        reviews,
        transitions: HashMap::new(),
        runs,
        archived,
        live_daemons,
        activity: HashMap::new(),
    };
    // Only the legacy top-level candidates need their last row written: every other rule reads a
    // fact the index already carries. One call per project file, and only for the few ids.
    let legacy_ids: Vec<String> = stubs
        .iter()
        .filter(|s| {
            s.parent_id.is_none()
                && !f.owners.contains_key(&s.id)
                && !daemon_live(&s.workspace_root, &f.live_daemons)
                && !operators_own(s, None)
                && (matches!(
                    s.role.as_deref(),
                    Some("leticode" | "orchestrator" | "coder")
                ) || matches!(s.origin.as_deref(), Some("package" | "queue"))
                    || (!Path::new(&s.workspace_root).exists()
                        && super::worktree::is_worktree_path(&s.workspace_root)))
        })
        .map(|s| s.id.clone())
        .collect();
    if !legacy_ids.is_empty() {
        for s in std::iter::once(store).chain(others.iter()) {
            if let Ok(found) = s.session_last_activity_many(&legacy_ids) {
                f.activity.extend(found);
            }
        }
    }
    // Only the rows a reviewer here can name, and only rows that moved inside the window.
    let wanted: HashSet<String> = stubs
        .iter()
        .filter(|s| is_reviewer(s))
        .filter_map(|s| reviewer_row(s, &f).map(|r| r.id.clone()))
        .filter(|id| {
            f.reviews
                .get(id)
                .is_some_and(|r| r.updated_ms as i64 >= since_ms)
        })
        .collect();
    for id in wanted {
        let moves = store.transitions("review", &id).unwrap_or_default();
        f.transitions.insert(id, moves);
    }
    let mut picked: Vec<(&SessionStub, Settled, i64)> = stubs
        .iter()
        .filter_map(|s| rule_for(s, &f, now_ms).map(|(rule, at)| (s, rule, at)))
        .filter(|(_, _, at)| *at >= since_ms && before_ms.is_none_or(|b| *at < b))
        .collect();
    if limit.is_some() {
        picked.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.id.cmp(&b.0.id)));
    }
    if picked.is_empty() {
        return Vec::new();
    }
    let held = holds(store, &others);
    let mut out = Vec::new();
    let mut taken = 0usize;
    for (s, rule, at_ms) in picked {
        if limit.is_some_and(|l| taken >= l) {
            break;
        }
        let mut refused = refusal(store, s, f.owners.get(&s.id), &held, here, live, &rule);
        let mut expired_asks = Vec::new();
        // A stale ask stops holding an otherwise settled session: it is expired on the board
        // (the question stays, with the expiry written as its reply) and said on the line.
        if refused.as_deref() == Some("an ask is open")
            && now_ms.saturating_sub(at_ms) > ASK_STALE_MS
        {
            let questions = held.asks.get(&s.id).cloned().unwrap_or_default();
            match act {
                Some(_) => match expire_asks(store, &others, &s.id) {
                    Ok(qs) if !qs.is_empty() => {
                        refused = None;
                        expired_asks = qs;
                    }
                    Ok(_) => {}
                    Err(why) => refused = Some(format!("the ask could not be expired: {why}")),
                },
                None => {
                    refused = None;
                    expired_asks = questions;
                }
            }
        }
        let archived = match (&refused, act) {
            (None, Some(act)) => act(&s.id, &rule.reason()).is_ok(),
            _ => false,
        };
        if refused.is_none() {
            taken += 1;
        }
        out.push(Decision {
            id: s.id.clone(),
            rule,
            at_ms,
            refused,
            archived,
            expired_asks,
        });
    }
    out
}

/// Expire every operator ask on `id`'s board: the question stays as the edge's `question`, and
/// the reply says it expired, so nothing is deleted and `operator_asks` no longer counts it. The
/// project file a sweep opened read-only is reopened for this one write.
fn expire_asks(store: &Store, others: &[Store], id: &str) -> Result<Vec<String>, String> {
    let mut questions = Vec::new();
    for s in std::iter::once(store).chain(others.iter()) {
        let Ok(mut todos) = s.todos(id) else {
            continue;
        };
        let mut changed = false;
        for item in &mut todos {
            for need in &mut item.needs {
                if let TodoNeed::Operator { question, .. } = need {
                    let q = question.trim().to_string();
                    let reply = format!(
                        "expired — the question waited more than 7 days with no answer and the \
                         session was archived; reopen it with `letibot --session {id}`"
                    );
                    *need = TodoNeed::Answered {
                        question: q.clone(),
                        reply,
                        ask: None,
                    };
                    if !q.is_empty() && !questions.contains(&q) {
                        questions.push(q);
                    }
                    changed = true;
                }
            }
        }
        if !changed {
            continue;
        }
        match s.put_todos(id, &todos) {
            Ok(()) => {}
            Err(_) => {
                let Some(path) = s.path() else {
                    return Err("the board is in a store with no path".into());
                };
                let w = Store::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
                w.put_todos(id, &todos).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(questions)
}

/// The plain write, for a caller with no roster to update.
pub fn write_to(store: &Store) -> impl Fn(&str, &str) -> Result<(), String> + '_ {
    move |id, reason| {
        store
            .set_archived(id, true, Some(reason))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// No daemon's view: every writer claim is judged from the store and `/proc`.
pub fn no_daemon(_: &str) -> Option<Option<String>> {
    None
}
