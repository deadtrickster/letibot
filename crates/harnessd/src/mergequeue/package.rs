//! Failures and review comments back to the package that owns the branch
//! (`docs/design/failures-to-owner.md`).
//!
//! A branch a package owns has an owner that can be told and, when it has ended, reopened. A
//! branch nobody's package owns is today's path exactly: the root/workspace fallback, the owed
//! refusal, the operator warning - and nothing here.

use std::path::Path;

use letibot_tokencore::store::{
    Archived, MergeRow, ReviewRow, Store, StoreError,
};

use super::serve::QueueDoor;

/// How many automatic round trips one branch gets back to its package when `[queue]
/// package_rounds` says nothing: three, so a package is given a few tries and then a person has it.
pub const PACKAGE_ROUNDS: u32 = 3;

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
    _store: &Store,
    _branch: &str,
    _session_id: &str,
    _worktree: Option<&str>,
) -> Option<String> {
    None
}

/// The package session that owns a branch, from the three facts that name one.
pub fn owner_of(
    _branch: &str,
    _session_id: &str,
    _worktree: Option<&str>,
    _is_package: &dyn Fn(&str) -> bool,
    _by_short_id: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    None
}

/// Whether `id` is a package session: the owner row the bridge wrote before the session existed,
/// or the origin the daemon wrote at open.
pub fn is_package_session(_store: &Store, _id: &str) -> bool {
    false
}

/// Send `text` to `owner` unless this branch's budget is spent or this failure was already sent.
pub fn route(
    _store: &Store,
    _door: &dyn QueueDoor,
    _rounds: u32,
    _repository: &str,
    _branch: &str,
    _owner: &str,
    _once: &str,
    _now: u64,
    _text: &dyn Fn(u32) -> String,
) -> Result<Routed, StoreError> {
    Ok(Routed::NoPackage)
}

/// The one message a package gets when its branch's landing gate goes red.
pub fn gate_message(
    _row: &MergeRow,
    _review: Option<&ReviewRow>,
    _round: u32,
    _rounds: u32,
    _log: Option<&Path>,
    _log_text: Option<&str>,
) -> String {
    String::new()
}

/// The one message a package gets when its branch's review is refused with comments.
pub fn review_message(
    _r: &ReviewRow,
    _reasons: &[String],
    _round: u32,
    _rounds: u32,
) -> String {
    String::new()
}

/// The warning raised once when a branch's round trips are spent.
pub fn spent_warning(_repository: &str, _branch: &str, _rounds: u32) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_sessionlog::SessionEvent;
    use letibot_tokencore::store::{
        MergeGateOutcome, MergeGateStep, MergePriority, MergeState, OwnerKind, OwnerRow,
        ReviewKind, ReviewState, SessionRecord,
    };
    use std::sync::Mutex;

    fn store() -> (Store, letibot_testenv::TempDir) {
        let dir = letibot_testenv::TempDir::new("letibot-package");
        (Store::open(&dir.join("store.db")).unwrap(), dir)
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

    /// A session that is a package by its origin (the daemon's write) and one by its owner row
    /// (the bridge's write): both are the same fact in the two places it is kept.
    fn a_package(store: &Store, id: &str) {
        a_session(store, id, Some("package"));
    }

    fn a_package_owner_row(store: &Store, id: &str) {
        a_session(store, id, None);
        store
            .put_owner(&OwnerRow::live(id, OwnerKind::Package, Some("/repo".into()), 1))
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
        fn with_live(mut self, id: &str) -> Self {
            self.live.get_mut().unwrap().push(id.into());
            self
        }
        fn with_package(mut self, id: &str) -> Self {
            self.packages.get_mut().unwrap().push(id.into());
            self
        }
        fn refusing(mut self, id: &str, why: &str) -> Self {
            self.refused.get_mut().unwrap().push((id.into(), why.into()));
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
        assert_eq!(
            owner_of_row(&store, "agent/x", "s-operator", None),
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
            owner_of_row(&store, "agent/thing", "s-op", Some("/w/.claude/worktrees/thing")),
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
            let out = route(
                &store,
                &door,
                3,
                "/repo",
                "pk/12345678/thing",
                "s-pkg",
                &once,
                100 + i as u64,
                &|n| format!("message {n}"),
            )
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
            "/repo",
            "pk/12345678/thing",
            "s-pkg",
            "pkgfail:/repo:m-r-1:head9",
            200,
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
        let first = route(
            &store,
            &door,
            3,
            "/repo",
            "pk/12345678/thing",
            "s-pkg",
            once,
            100,
            &|n| format!("message {n}"),
        )
        .unwrap();
        assert_eq!(first, Routed::Told { round: 1 });
        let second = route(
            &store,
            &door,
            3,
            "/repo",
            "pk/12345678/thing",
            "s-pkg",
            once,
            101,
            &|n| format!("message {n}"),
        )
        .unwrap();
        assert_eq!(second, Routed::Already, "a re-read is not news");
        assert_eq!(door.told().len(), 1);
        assert_eq!(
            store.told("pkgrt:/repo:pk/12345678/thing").unwrap().map(|t| t.count),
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
            "/repo",
            "pk/12345678/thing",
            "s-pkg",
            "pkgfail:/repo:m-r-1:aaaa1111",
            100,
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
            "/repo",
            "pk/12345678/thing",
            "s-pkg",
            "pkgfail:/repo:m-r-1:aaaa1111",
            100,
            &|n| format!("message {n}"),
        )
        .unwrap();
        assert!(matches!(out, Routed::Unreachable(_)), "{out:?}");
        assert!(!out.handled(), "today's path is the one left");
        assert_eq!(door.told().len(), 0);
        assert_eq!(
            store.told("pkgrt:/repo:pk/12345678/thing").unwrap().map(|t| t.count),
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
        assert!(said.contains("cargo test --workspace"), "the failing step: {said}");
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
            said.contains("fix on this branch") && said.contains("re-enqueue"),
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
        assert!(!said.contains("The gate's log"), "no log path when there is none: {said}");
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
            said.contains("fix on this branch") && said.contains("re-enqueue"),
            "the ask: {said}"
        );
        assert!(said.contains("round trip 1 of 3"), "{said}");
    }
}
