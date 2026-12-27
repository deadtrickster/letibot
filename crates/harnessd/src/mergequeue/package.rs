//! Failures and review comments back to the package that owns the branch
//! (`docs/design/failures-to-owner.md`).
//!
//! A branch a package owns has an owner that can be told and, when it has ended, reopened. A
//! branch nobody's package owns is today's path exactly: the root/workspace fallback, the owed
//! refusal, the operator warning - and nothing here.

use std::path::Path;

use letibot_tokencore::store::{Archived, MergeRow, OwnerKind, ReviewRow, Store, StoreError};

use super::serve::QueueDoor;
use super::{gate, notices};

/// How many automatic round trips one branch gets back to its package when `[queue]
/// package_rounds` says nothing: three, so a package is given a few tries and then a person has it.
pub use super::settings::PACKAGE_ROUNDS;

/// What one automatic route came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Routed {
    /// The package was told; `round` is the round trip this message spent, 1-based.
    Told { round: u32 },
    /// This failure was already sent to the package - a second pass or a re-read is not news.
    Already,
    /// No package owns the branch.
    NoPackage,
    /// The branch's round trips are spent: today's path is the one left.
    Spent { first: bool },
    /// The package could not be reached (not live and not reopenable, or the delivery failed).
    Unreachable(String),
}

impl Routed {
    /// The package was told, now or earlier: nothing else is owed to it for this failure.
    pub fn handled(&self) -> bool {
        matches!(self, Routed::Told { .. } | Routed::Already)
    }
}

/// The package session that owns a branch, when one does - see [`owner_of`].
pub fn owner_of_row(
    store: &Store,
    branch: &str,
    session_id: &str,
    worktree: Option<&str>,
) -> Option<String> {
    let is_package = |id: &str| is_package_session(store, id);
    let by_short_id = |sid8: &str| -> Option<String> {
        // The owner rows first: the shared file of a split store holds those and no sessions.
        let owned = store.owners().ok().and_then(|os| {
            os.into_iter()
                .map(|o| o.id)
                .find(|id| letibot_tools::remote::short_branch_id(id) == sid8)
        });
        owned.or_else(|| {
            store
                .list_sessions_archived(Archived::Any)
                .ok()?
                .into_iter()
                .map(|s| s.id)
                .find(|id| letibot_tools::remote::short_branch_id(id) == sid8)
        })
    };
    owner_of(branch, session_id, worktree, &is_package, &by_short_id)
}

/// The package session that owns a branch, from the three facts that name one: the session that
/// put the row up, the owner directory of its worktree, and the `pk/<sid8>/<name>` branch name
/// (`lifecycle::worktree::branch_name`). The first that names a package wins; `None` for a branch
/// no package owns.
pub fn owner_of(
    branch: &str,
    session_id: &str,
    worktree: Option<&str>,
    is_package: &dyn Fn(&str) -> bool,
    by_short_id: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if !session_id.is_empty() && is_package(session_id) {
        return Some(session_id.to_string());
    }
    if let Some(wt) = worktree
        && let Some(id) = owner_in_worktree(wt)
        && is_package(&id)
    {
        return Some(id);
    }
    let sid8 = owner_in_branch(branch)?;
    by_short_id(sid8).filter(|id| is_package(id))
}

/// The session whose `wt` directory a worktree sits in: `<gc root>/<box>/<session>/wt/<package>`
/// is the tree `lifecycle::worktree::make_from` cut for `<session>`.
pub fn owner_in_worktree(worktree: &str) -> Option<String> {
    let parts: Vec<&std::ffi::OsStr> = Path::new(worktree)
        .components()
        .map(|c| c.as_os_str())
        .collect();
    parts.windows(2).find_map(|w| {
        let owner = w[0].to_string_lossy();
        let name = w[1].to_string_lossy();
        (name == "wt" && owner.starts_with("s-")).then(|| owner.into_owned())
    })
}

/// The eight-character tail a `pk/<sid8>/<name>` branch names its package by - the last usable
/// characters of the owner session's id (`short_branch_id`). `None` for any other branch.
pub fn owner_in_branch(branch: &str) -> Option<&str> {
    let rest = branch.strip_prefix("pk/")?;
    let (sid8, name) = rest.split_once('/')?;
    (!sid8.is_empty()
        && sid8.len() <= 8
        && !name.is_empty()
        && sid8.chars().all(|c| c.is_ascii_alphanumeric()))
    .then_some(sid8)
}

/// Whether `id` is a package session: the owner row the bridge wrote before the session existed,
/// or the origin the daemon wrote at open. A subagent, a reviewer, the queue's own session and an
/// operator's session are not packages.
pub fn is_package_session(store: &Store, id: &str) -> bool {
    if store
        .owner(id)
        .ok()
        .flatten()
        .is_some_and(|o| o.kind == OwnerKind::Package)
    {
        return true;
    }
    store
        .session(id)
        .ok()
        .flatten()
        .is_some_and(|s| s.origin.as_deref() == Some("package"))
}

fn round_key(repository: &str, branch: &str) -> String {
    format!("pkgrt:{repository}:{branch}")
}

fn spent_key(repository: &str, branch: &str) -> String {
    format!("pkgspent:{repository}:{branch}")
}

/// The warning raised once when a branch's automatic round trips are spent.
pub fn spent_warning(repository: &str, branch: &str, rounds: u32) -> String {
    let name = Path::new(repository)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| repository.to_string());
    format!(
        "`{branch}` has used its {rounds} automatic round trips back to the package that owns it \
         in {name}: the queue sends it no more. The next failure of this branch is the operator's \
         or the review's, as it was before the package route existed."
    )
}

/// One branch's route: the branch, its owner, the failure's once-mark, and when.
pub struct Route<'a> {
    pub repository: &'a str,
    pub branch: &'a str,
    pub owner: &'a str,
    /// The once-per-failure mark (`pkgfail:…` or `pkgrev:…`).
    pub once: &'a str,
    pub now: u64,
}

/// Send `text(round)` to the owner unless this branch's budget is spent or this failure was already
/// sent. A round trip is a message that was delivered: a package nobody could reach spends none.
pub fn route(
    store: &Store,
    door: &dyn QueueDoor,
    rounds: u32,
    at: Route<'_>,
    text: &dyn Fn(u32) -> String,
) -> Result<Routed, StoreError> {
    if store.told(at.once)?.is_some() {
        return Ok(Routed::Already);
    }
    let key = round_key(at.repository, at.branch);
    let used = store.told(&key)?.map(|t| t.count).unwrap_or(0);
    if rounds == 0 || used >= rounds {
        let first = store.tell_once(&spent_key(at.repository, at.branch), at.now)?;
        return Ok(Routed::Spent { first });
    }
    let round = used + 1;
    if !door.session_live(at.owner)
        && let Err(why) = door.reopen_session(at.owner)
    {
        return Ok(Routed::Unreachable(why));
    }
    match door.deliver_session(at.owner, &text(round)) {
        Ok(_) => {
            store.tell_once(at.once, at.now)?;
            store.tell_again(&key, at.now)?;
            Ok(Routed::Told { round })
        }
        Err(why) => Ok(Routed::Unreachable(why)),
    }
}

/// What a red landing gate says: the merge row, the review row that put it up, and the kept log
/// with the text read out of it.
pub struct GateFailure<'a> {
    pub row: &'a MergeRow,
    pub review: Option<&'a ReviewRow>,
    pub log: Option<&'a Path>,
    pub log_text: Option<&'a str>,
}

/// Route a branch's red landing gate to the package that owns it. Today's notices (`merge_failed`
/// and the project's root) are raised by the caller as they always were; this only adds the one
/// message to the package.
pub fn route_gate(
    store: &Store,
    door: &dyn QueueDoor,
    settings: &super::settings::QueueSettings,
    failed: GateFailure<'_>,
    raise: &dyn Fn(&str, String),
) -> Routed {
    let GateFailure {
        row,
        review,
        log,
        log_text,
    } = failed;
    let (session, wt) = match review {
        Some(r) => (r.session_id.as_str(), r.worktree.as_deref()),
        None => ("", row.worktree.as_deref()),
    };
    let Some(owner) = door.owning_package(&row.branch, session, wt) else {
        return Routed::NoPackage;
    };
    let rounds = settings.package_rounds;
    let sha = row
        .rebased_sha
        .clone()
        .unwrap_or_else(|| row.approved_sha.clone());
    let once = format!("pkgfail:{}:{}:{sha}", row.repository, row.id);
    let out = route(
        store,
        door,
        rounds,
        Route {
            repository: &row.repository,
            branch: &row.branch,
            owner: &owner,
            once: &once,
            now: gate::now_ms(),
        },
        &|n| gate_message(row, review, n, rounds, log, log_text),
    );
    match out {
        Ok(Routed::Spent { first: true }) => {
            raise(
                "package_rounds_spent",
                spent_warning(&row.repository, &row.branch, rounds),
            );
            Routed::Spent { first: true }
        }
        Ok(out) => out,
        Err(e) => {
            eprintln!(
                "  merge queue: `{}` was not routed to its package: {e}",
                row.id
            );
            Routed::Unreachable(e.to_string())
        }
    }
}

/// Route a branch's refused review, with the reviewer's comments, to the package that owns it.
/// `handled()` is the caller's answer to *deliver today's refusal or not*: a package that was told
/// is not told twice.
pub fn route_review(p: &super::review::Pool<'_>, r: &ReviewRow, reasons: &[String]) -> Routed {
    let Some(door) = p.door else {
        return Routed::NoPackage;
    };
    let Some(owner) = door.owning_package(&r.branch, &r.session_id, r.worktree.as_deref()) else {
        return Routed::NoPackage;
    };
    let rounds = (p.settings)(Path::new(&r.repository))
        .map(|s| s.package_rounds)
        .unwrap_or(PACKAGE_ROUNDS);
    let once = format!("pkgrev:{}:{}:{}", r.repository, r.id, r.head_sha);
    let out = route(
        p.store,
        door,
        rounds,
        Route {
            repository: &r.repository,
            branch: &r.branch,
            owner: &owner,
            once: &once,
            now: gate::now_ms(),
        },
        &|n| review_message(r, reasons, n, rounds),
    );
    match out {
        Ok(Routed::Spent { first: true }) => {
            p.raise(
                &r.repository,
                "package_rounds_spent",
                spent_warning(&r.repository, &r.branch, rounds),
            );
            Routed::Spent { first: true }
        }
        Ok(out) => out,
        Err(e) => {
            eprintln!(
                "  review queue: `{}` was not routed to its package: {e}",
                r.id
            );
            Routed::Unreachable(e.to_string())
        }
    }
}

/// The one message a package gets when its branch's landing gate goes red: the failing step, the
/// failing tests grouped by the message each printed, the log path, and the ask.
pub fn gate_message(
    row: &MergeRow,
    review: Option<&ReviewRow>,
    round: u32,
    rounds: u32,
    log: Option<&Path>,
    log_text: Option<&str>,
) -> String {
    let sha: String = row
        .rebased_sha
        .clone()
        .unwrap_or_else(|| row.approved_sha.clone())
        .chars()
        .take(12)
        .collect();
    let review_id = review
        .map(|r| format!(" (review `{}`)", r.id))
        .unwrap_or_default();
    let mut out = format!(
        "[queue] the landing gate of `{}` (`{}`{review_id}) FAILED on `{}` at {sha}: this is your \
         branch's failure to fix.",
        row.branch, row.id, row.target
    );
    match notices::failing_step(&row.gate_steps) {
        Some((n, of, s, _tail)) => {
            out.push_str(&format!(
                "\n\nThe failing step is {n} of {of}: `{}`.",
                s.command
            ));
            let groups = log_text.map(gate::failure_groups).unwrap_or_default();
            if !groups.is_empty() {
                out.push_str("\n\nFailing tests, grouped by the message each printed:\n");
                out.push_str(&render_groups(&groups));
            } else {
                let excerpt = s.output.trim();
                if !excerpt.is_empty() {
                    out.push_str(&format!(
                        "\n\nWhat the step's output says (the queue's excerpt of it):\n\n```\n\
                         {excerpt}\n```"
                    ));
                }
            }
        }
        None => {
            let evidence = gate::for_the_model(&row.evidence);
            let evidence = evidence.trim();
            if !evidence.is_empty() {
                out.push_str(&format!("\n\nThe queue's words:\n\n```\n{evidence}\n```"));
            }
        }
    }
    if let Some(log) = log {
        out.push_str(&format!("\n\nThe gate's log: `{}`", log.display()));
    }
    out.push_str(&format!(
        "\n\nFix on this branch (`{branch}`), commit, push, and re-enqueue it (`queue` action \
         `enqueue`, branch `{branch}`). Automatic round trip {round} of {rounds}; after that the \
         queue leaves this branch to the operator.",
        branch = row.branch,
    ));
    out
}

/// The failing tests, one line per distinct message, the tests that printed it, and the first
/// lines of it.
fn render_groups(groups: &[gate::FailureGroup]) -> String {
    let mut out = String::new();
    for g in groups {
        let tests: Vec<String> = g.tests.iter().map(|t| format!("`{t}`")).collect();
        out.push_str(&format!(
            "- `{}` — {} {}: {}\n",
            g.message,
            g.tests.len(),
            if g.tests.len() == 1 { "test" } else { "tests" },
            tests.join(", ")
        ));
        for line in &g.head {
            out.push_str(&format!("    `{}`\n", line.trim()));
        }
    }
    out.trim_end().to_string()
}

/// The one message a package gets when its branch's review is refused with comments: the reasons
/// on the row, the head they were written at, and the ask.
pub fn review_message(r: &ReviewRow, reasons: &[String], round: u32, rounds: u32) -> String {
    let list = if reasons.is_empty() {
        "  - (the reviewer gave no reasons)".to_string()
    } else {
        reasons
            .iter()
            .map(|x| format!("  - {x}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let by = r
        .verdict_by
        .as_deref()
        .filter(|b| !b.trim().is_empty())
        .map(|b| format!(" by `{b}`"))
        .unwrap_or_default();
    format!(
        "[queue] the review of `{branch}` (`{id}`) REFUSED it at {head}{by} — the comments left on \
         the queue row:\n\n{list}\n\nFix on this branch (`{branch}`), commit, push, and re-enqueue \
         it (`queue` action `enqueue`, branch `{branch}`): a new head goes back to review. \
         Automatic round trip {round} of {rounds}; after that the queue leaves this branch to the \
         operator.",
        branch = r.branch,
        id = r.id,
        head = r.head_sha.chars().take(12).collect::<String>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_sessionlog::SessionEvent;
    use letibot_tokencore::store::{
        MergeGateOutcome, MergeGateStep, MergePriority, MergeState, OwnerRow, ReviewKind,
        ReviewState, SessionRecord,
    };
    use std::sync::Mutex;

    fn store() -> (Store, letibot_testenv::TempDir) {
        let dir = letibot_testenv::TempDir::new("letibot-package");
        (Store::open(&dir.join("store.db")).unwrap(), dir)
    }

    /// One branch's route: `pk/12345678/thing` in `/repo`, to `owner`, for this failure.
    fn at<'a>(owner: &'a str, once: &'a str, now: u64) -> Route<'a> {
        Route {
            repository: "/repo",
            branch: "pk/12345678/thing",
            owner,
            once,
            now,
        }
    }

    fn a_session(store: &Store, id: &str, origin: Option<&str>) {
        store
            .put_session(&SessionRecord {
                id: id.into(),
                title: None,
                model_id: "m".into(),
                dialect_sha: "d".into(),
                workspace_root: "/repo".into(),
                owner: "op".into(),
                approvers: vec![],
                role: None,
                parent_session_id: None,
            })
            .unwrap();
        if let Some(o) = origin {
            store.set_session_origin(id, o).unwrap();
        }
    }

    /// A session that is a package by its origin (the daemon's write).
    fn a_package(store: &Store, id: &str) {
        a_session(store, id, Some("package"));
    }

    /// A session that is a package by its owner row (the bridge's write) and nothing else.
    fn a_package_owner_row(store: &Store, id: &str) {
        a_session(store, id, None);
        store
            .put_owner(&OwnerRow::live(
                id,
                OwnerKind::Package,
                Some("/repo".into()),
                1,
            ))
            .unwrap();
    }

    #[derive(Default)]
    struct Door {
        live: Mutex<Vec<String>>,
        packages: Mutex<Vec<String>>,
        reopened: Mutex<Vec<String>>,
        told: Mutex<Vec<(String, String)>>,
        /// A package that cannot be reopened: the id and why.
        refused: Mutex<Vec<(String, String)>>,
    }

    impl Door {
        fn with_live(self, id: &str) -> Self {
            self.live.lock().unwrap().push(id.into());
            self
        }
        fn refusing(self, id: &str, why: &str) -> Self {
            self.refused.lock().unwrap().push((id.into(), why.into()));
            self
        }
        fn told(&self) -> Vec<(String, String)> {
            self.told.lock().unwrap().clone()
        }
        fn reopened(&self) -> Vec<String> {
            self.reopened.lock().unwrap().clone()
        }
    }

    impl QueueDoor for Door {
        fn announce(&self, _event: SessionEvent) {}
        fn ring_reviewers(&self) {}
        fn ring_project(&self, session_id: &str) -> Result<String, String> {
            Ok(format!("rang {session_id}"))
        }
        fn owning_package(
            &self,
            branch: &str,
            session_id: &str,
            worktree: Option<&str>,
        ) -> Option<String> {
            let packages = self.packages.lock().unwrap();
            owner_of(
                branch,
                session_id,
                worktree,
                &|id| packages.iter().any(|p| p == id),
                &|sid8| {
                    packages
                        .iter()
                        .find(|id| letibot_tools::remote::short_branch_id(id) == sid8)
                        .cloned()
                },
            )
        }
        fn reopen_session(&self, session_id: &str) -> Result<(), String> {
            if let Some((_, why)) = self
                .refused
                .lock()
                .unwrap()
                .iter()
                .find(|(id, _)| id == session_id)
            {
                return Err(why.clone());
            }
            self.reopened.lock().unwrap().push(session_id.to_string());
            self.live.lock().unwrap().push(session_id.to_string());
            Ok(())
        }
        fn deliver_session(&self, session_id: &str, text: &str) -> Result<String, String> {
            self.told
                .lock()
                .unwrap()
                .push((session_id.to_string(), text.to_string()));
            Ok(format!("`{session_id}` was told"))
        }
        fn session_live(&self, session_id: &str) -> bool {
            self.live.lock().unwrap().iter().any(|s| s == session_id)
        }
        fn sees_sessions(&self) -> bool {
            true
        }
    }

    fn merge_row(branch: &str, steps: Vec<MergeGateStep>) -> MergeRow {
        MergeRow {
            id: "m-r-1".into(),
            review_id: "r-1".into(),
            repository: "/repo".into(),
            target: "main".into(),
            branch: branch.into(),
            worktree: None,
            approved_sha: "aaaa1111bbbb2222".into(),
            approved_by: "reviewer:r-1".into(),
            priority: MergePriority::Subagent,
            fixes: None,
            state: MergeState::Failed,
            owner: String::new(),
            onto_sha: None,
            rebased_sha: Some("aaaa1111bbbb2222".into()),
            landed_sha: None,
            pushed: String::new(),
            gate_steps: steps,
            evidence: "the gate failed".into(),
            created_ms: 10,
            state_ms: 20,
            updated_ms: 20,
        }
    }

    fn review_row(branch: &str, session_id: &str, worktree: Option<&str>) -> ReviewRow {
        ReviewRow {
            id: "r-1".into(),
            repository: "/repo".into(),
            target: "main".into(),
            kind: ReviewKind::Branch,
            session_id: session_id.into(),
            branch: branch.into(),
            worktree: worktree.map(str::to_string),
            base_sha: "base".into(),
            head_sha: "head1234".into(),
            brief: "the work".into(),
            priority: MergePriority::Subagent,
            fixes: None,
            state: ReviewState::Rejected,
            owner: String::new(),
            reviewer: None,
            deadline_ms: None,
            attempts: 1,
            failure: String::new(),
            verdict: Some("reject".into()),
            verdict_by: Some("reviewer:r-1".into()),
            reviewed_sha: Some("head1234".into()),
            reviewed_base: None,
            reasons: vec!["the test does not assert the new behaviour".into()],
            files: vec![],
            commands: vec![],
            evidence: "rejected".into(),
            created_ms: 1,
            state_ms: 2,
            updated_ms: 2,
        }
    }

    /// Two tests that printed one assertion and one that printed another, as libtest writes them.
    const LIBTEST: &str = "\
running 3 tests
test a::one ... FAILED
test a::two ... FAILED
test b::three ... FAILED

failures:

---- a::one stdout ----
thread 'a::one' panicked at crates/a/src/lib.rs:10:5:
assertion `left == right` failed: 1 == 2
  left: 1
 right: 2

---- a::two stdout ----
thread 'a::two' panicked at crates/a/src/lib.rs:20:5:
assertion `left == right` failed: 1 == 2
  left: 1
 right: 2

---- b::three stdout ----
thread 'b::three' panicked at crates/b/src/lib.rs:7:9:
called `Option::unwrap()` on a `None` value

failures:
    a::one
    a::two
    b::three

test result: FAILED. 0 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
";

    #[test]
    fn the_session_that_enqueued_a_branch_owns_it_when_it_is_a_package() {
        let (store, _d) = store();
        a_package(&store, "s-pkg");
        assert_eq!(
            owner_of_row(&store, "agent/x", "s-pkg", None),
            Some("s-pkg".to_string()),
            "the package that enqueued its own branch"
        );
        a_session(&store, "s-op", Some("operator"));
        assert_eq!(
            owner_of_row(&store, "agent/x", "s-op", None),
            None,
            "an operator's session owns no branch as a package"
        );
    }

    #[test]
    fn a_package_is_the_owner_row_the_bridge_wrote_and_the_origin_the_daemon_wrote() {
        let (store, _d) = store();
        a_package_owner_row(&store, "s-bridge");
        a_session(&store, "s-op", Some("operator"));
        a_session(&store, "s-child", None);
        assert!(is_package_session(&store, "s-bridge"), "the owner row");
        assert!(!is_package_session(&store, "s-op"), "an operator's");
        assert!(!is_package_session(&store, "s-child"), "a child");
    }

    #[test]
    fn a_worktrees_owner_directory_names_the_package() {
        let (store, _d) = store();
        a_package(&store, "s-1798387452183240514");
        let wt = "/home/dead/.cache/letibot/gc/lab2x1/s-1798387452183240514/wt/thing";
        assert_eq!(
            owner_of_row(&store, "agent/thing", "s-elsewhere", Some(wt)),
            Some("s-1798387452183240514".to_string()),
            "the session whose `wt` directory the tree sits in"
        );
    }

    #[test]
    fn a_pk_branch_names_its_package_by_the_eight_character_tail() {
        let (store, _d) = store();
        a_package(&store, "s-1798387452183240514");
        let sid8 = letibot_tools::remote::short_branch_id("s-1798387452183240514");
        assert_eq!(
            owner_of_row(&store, &format!("pk/{sid8}/thing"), "s-child", None),
            Some("s-1798387452183240514".to_string()),
            "the branch `lifecycle::worktree::branch_name` cut for that package"
        );
    }

    #[test]
    fn a_branch_no_package_owns_has_no_owner() {
        let (store, _d) = store();
        a_session(&store, "s-op", Some("operator"));
        a_session(&store, "s-child", None);
        assert_eq!(
            owner_of_row(
                &store,
                "agent/thing",
                "s-op",
                Some("/w/.claude/worktrees/thing")
            ),
            None,
            "an operator's branch is nobody's package"
        );
        assert_eq!(
            owner_of_row(&store, "pk/deadbeef/thing", "s-child", None),
            None,
            "a `pk` branch whose package is not in the store has no owner"
        );
    }

    #[test]
    fn the_round_trip_budget_stops_after_n_delivered_messages() {
        let (store, _d) = store();
        let door = Door::default().with_live("s-pkg");
        let mut told = 0;
        for i in 0..5u32 {
            let once = format!("pkgfail:/repo:m-r-1:head{i}");
            let out = route(&store, &door, 3, at("s-pkg", &once, 100 + i as u64), &|n| {
                format!("message {n}")
            })
            .unwrap();
            match out {
                Routed::Told { round } => {
                    told += 1;
                    assert_eq!(round, i + 1, "the round trip counts from 1");
                }
                Routed::Spent { first } => {
                    assert!(first, "the first time the budget is spent is the warning");
                    break;
                }
                other => panic!("a failure inside the budget is told: {other:?}"),
            }
        }
        assert_eq!(told, 3, "three round trips, then nothing");
        assert_eq!(door.told().len(), 3);
        assert_eq!(door.told()[2].1, "message 3");

        let again = route(
            &store,
            &door,
            3,
            at("s-pkg", "pkgfail:/repo:m-r-1:head9", 200),
            &|n| format!("message {n}"),
        )
        .unwrap();
        assert_eq!(
            again,
            Routed::Spent { first: false },
            "the budget is spent once and the warning is not raised again"
        );
        assert_eq!(door.told().len(), 3, "no message after the budget");
    }

    #[test]
    fn one_failure_is_told_once_and_spends_one_round_trip() {
        let (store, _d) = store();
        let door = Door::default().with_live("s-pkg");
        let once = "pkgfail:/repo:m-r-1:aaaa1111";
        let first = route(&store, &door, 3, at("s-pkg", once, 100), &|n| {
            format!("message {n}")
        })
        .unwrap();
        assert_eq!(first, Routed::Told { round: 1 });
        let second = route(&store, &door, 3, at("s-pkg", once, 101), &|n| {
            format!("message {n}")
        })
        .unwrap();
        assert_eq!(second, Routed::Already, "a re-read is not news");
        assert_eq!(door.told().len(), 1);
        assert_eq!(
            store
                .told("pkgrt:/repo:pk/12345678/thing")
                .unwrap()
                .map(|t| t.count),
            Some(1),
            "one round trip, not two"
        );
    }

    #[test]
    fn a_package_that_is_not_live_is_reopened_before_it_is_told() {
        let (store, _d) = store();
        let door = Door::default();
        let out = route(
            &store,
            &door,
            3,
            at("s-pkg", "pkgfail:/repo:m-r-1:aaaa1111", 100),
            &|n| format!("message {n}"),
        )
        .unwrap();
        assert_eq!(out, Routed::Told { round: 1 });
        assert_eq!(door.reopened(), vec!["s-pkg".to_string()], "reopened first");
        assert_eq!(door.told().len(), 1);
    }

    #[test]
    fn a_package_that_cannot_be_reopened_is_unreachable_and_spends_nothing() {
        let (store, _d) = store();
        let door = Door::default().refusing("s-pkg", "it is in neither this daemon nor the store");
        let out = route(
            &store,
            &door,
            3,
            at("s-pkg", "pkgfail:/repo:m-r-1:aaaa1111", 100),
            &|n| format!("message {n}"),
        )
        .unwrap();
        assert!(matches!(out, Routed::Unreachable(_)), "{out:?}");
        assert!(!out.handled(), "today's path is the one left");
        assert_eq!(door.told().len(), 0);
        assert_eq!(
            store
                .told("pkgrt:/repo:pk/12345678/thing")
                .unwrap()
                .map(|t| t.count),
            None,
            "no round trip was spent on a message nobody read"
        );
    }

    #[test]
    fn a_gate_failure_message_groups_tests_by_the_message_they_printed_and_names_the_log() {
        let row = merge_row(
            "pk/12345678/thing",
            vec![MergeGateStep {
                command: "cargo test --workspace".into(),
                outcome: MergeGateOutcome::Failed,
                output: "the excerpt the row keeps".into(),
                started_ms: 1,
                elapsed_ms: 2,
            }],
        );
        let log = Path::new("/landing/gate-logs/letibot-1a2b-step1.log");
        let said = gate_message(&row, None, 1, 3, Some(log), Some(LIBTEST));
        assert!(said.contains("pk/12345678/thing"), "{said}");
        assert!(said.contains("m-r-1"), "the merge row: {said}");
        assert!(
            said.contains("cargo test --workspace"),
            "the failing step: {said}"
        );
        assert!(
            said.contains("assertion `left == right` failed: 1 == 2"),
            "the message the tests printed: {said}"
        );
        assert!(
            said.contains("2 tests") && said.contains("a::one") && said.contains("a::two"),
            "both tests under one message: {said}"
        );
        assert!(
            said.contains("called `Option::unwrap()` on a `None` value")
                && said.contains("b::three"),
            "the other message and its test: {said}"
        );
        assert!(
            said.contains("/landing/gate-logs/letibot-1a2b-step1.log"),
            "the log path: {said}"
        );
        assert!(
            said.contains("Fix on this branch") && said.contains("re-enqueue"),
            "the ask: {said}"
        );
        assert!(said.contains("round trip 1 of 3"), "the budget: {said}");
    }

    #[test]
    fn a_gate_failure_message_without_a_readable_log_quotes_the_rows_evidence() {
        let row = merge_row(
            "pk/12345678/thing",
            vec![MergeGateStep {
                command: "cargo test".into(),
                outcome: MergeGateOutcome::Failed,
                output: "thread 'a::one' panicked at src/lib.rs:1:1:\nthe assertion".into(),
                started_ms: 1,
                elapsed_ms: 2,
            }],
        );
        let said = gate_message(&row, None, 2, 3, None, None);
        assert!(said.contains("the assertion"), "{said}");
        assert!(
            !said.contains("The gate's log"),
            "no log path when there is none: {said}"
        );
        assert!(said.contains("round trip 2 of 3"), "{said}");
    }

    #[test]
    fn a_review_message_quotes_the_reviewers_reasons() {
        let r = review_row("pk/12345678/thing", "s-pkg", None);
        let reasons = vec![
            "the test does not assert the new behaviour".to_string(),
            "the helper is copied from the old module".to_string(),
        ];
        let said = review_message(&r, &reasons, 1, 3);
        assert!(said.contains("pk/12345678/thing"), "{said}");
        assert!(said.contains("r-1"), "the row: {said}");
        assert!(said.contains("head1234"), "the head judged: {said}");
        assert!(
            said.contains("the test does not assert the new behaviour")
                && said.contains("the helper is copied from the old module"),
            "every reason: {said}"
        );
        assert!(
            said.contains("Fix on this branch") && said.contains("re-enqueue"),
            "the ask: {said}"
        );
        assert!(said.contains("round trip 1 of 3"), "{said}");
    }

    #[test]
    fn a_branch_with_no_package_is_not_routed_and_spends_nothing() {
        let (store, _d) = store();
        let door = Door::default();
        let row = merge_row(
            "agent/thing",
            vec![MergeGateStep {
                command: "cargo test".into(),
                outcome: MergeGateOutcome::Failed,
                output: "red".into(),
                started_ms: 1,
                elapsed_ms: 2,
            }],
        );
        let out = route_gate(
            &store,
            &door,
            &super::super::settings::QueueSettings::default(),
            GateFailure {
                row: &row,
                review: None,
                log: None,
                log_text: None,
            },
            &|_, _| panic!("no warning for a branch no package owns"),
        );
        assert_eq!(out, Routed::NoPackage);
        assert_eq!(door.told().len(), 0);
        assert!(
            store.told_with_prefix("pkgrt:").unwrap().is_empty(),
            "no round trip is counted for a branch no package owns"
        );
    }
}
