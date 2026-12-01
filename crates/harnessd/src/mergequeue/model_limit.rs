//! A reviewer whose MODEL refused with a usage limit is not an attempt: nothing about the branch
//! was judged, and the clock that lifts the refusal is the provider's, not the branch's fault.
//! This is the review queue's copy of the rule [`crate::harness::limit`] applies to a session -
//! never fail on a limit with a known reset, park to the reset, and ask again the moment the door
//! says it has room rather than at the instant the provider named.

use letibot_tokencore::store::{ReviewRow, Store};

/// The clause a review waiting for a model limit leads its move (and `failure`) with - what
/// [`super::capacity::held_until`] holds the row by, what [`super::review::Pool::blocked_sentence`]
/// passes over, and what the pass re-reads to ask the door whether the limit has lifted.
pub const WAITING_FOR_LIMIT: &str = "waiting for a model limit to lift";

/// The longest a row is held before it asks again. A reset a week off is waited out in steps so a
/// lift the provider never published (a window lifted by hand, a plan changed) is still found, and
/// each step re-reads the door's own newest reset.
pub const LONGEST_HOLD_MS: u64 = 6 * 60 * 60 * 1000;

/// The limit a reviewer died under: which model refused, and the provider's own reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLimit {
    /// The model that refused, in `/models` spelling - the same words the session's row holds.
    pub model: String,
    /// The provider's own reset, Unix millis. Always ahead of the moment it was read.
    pub reset_ms: u64,
}

impl ModelLimit {
    /// How long the row is held from `now_ms` before it is tried again - the provider's reset,
    /// bounded by [`LONGEST_HOLD_MS`].
    pub fn hold_ms(&self, now_ms: u64) -> u64 {
        self.reset_ms.saturating_sub(now_ms).min(LONGEST_HOLD_MS)
    }
}

/// The limit the reviewer child died under, read off the row IT wrote: the one place a reader can
/// ask what a session that already ended was limited by, and ask AGAIN later - the failure's words
/// say only what the park said at the time. `None` when nothing is in force now.
pub fn the_reviewers_limit(store: &Store, reviewer: &str, now_ms: u64) -> Option<ModelLimit> {
    let (model, reset_ms) = crate::harness::limit::the_limit_in_the_row(store, reviewer, now_ms)?;
    Some(ModelLimit { model, reset_ms })
}

/// Is this waiting row held by a model-limit wait? The clause is the whole answer, and it is what
/// the row carries rather than what a reader has to remember about it.
pub fn is_a_limit_wait(r: &ReviewRow) -> bool {
    r.failure.starts_with(WAITING_FOR_LIMIT)
}

/// The limit a waiting row is held by, re-read from the reviewer it names. `None` says the wait is
/// over: not a limit clause, no limit left in that child's row, or the provider's instant has come.
/// The row keeps naming the child precisely so a later daemon can ask this again.
pub fn the_limit_it_waits_for(store: &Store, r: &ReviewRow, now_ms: u64) -> Option<ModelLimit> {
    if !is_a_limit_wait(r) {
        return None;
    }
    the_reviewers_limit(store, r.reviewer.as_deref()?, now_ms)
}

#[cfg(test)]
mod tests {
    use letibot_tokencore::store::{MergePriority, NewReview, ReviewKind, Store};

    use super::*;
    use crate::mergequeue::gate;

    fn store_with(tag: &str) -> (Store, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("letibot-model-limit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sessions.db");
        (Store::open(&path).unwrap(), path)
    }

    /// A session row carrying what a parked session leaves behind.
    fn park_the_session(store: &Store, id: &str, model: &str, reset_ms: u64) {
        store
            .put_session(&letibot_tokencore::store::SessionRecord {
                id: id.into(),
                title: None,
                model_id: model.into(),
                dialect_sha: "d".into(),
                workspace_root: "/tmp".into(),
                owner: "op".into(),
                approvers: vec![],
                role: Some("reviewer".into()),
                parent_session_id: None,
            })
            .unwrap();
        let state = serde_json::json!({
            "park": { "until_ms": reset_ms, "reset_ms": reset_ms, "model": model, "said": "limited" },
            "limited": { model: reset_ms },
        });
        store.set_limit_state(id, Some(&state.to_string())).unwrap();
    }

    fn row(store: &Store, id: &str, repo: &str) -> ReviewRow {
        store
            .enqueue_review(
                &NewReview {
                    id: id.into(),
                    repository: repo.into(),
                    target: "main".into(),
                    kind: ReviewKind::Branch,
                    session_id: "s-author".into(),
                    branch: "agent/pg".into(),
                    worktree: None,
                    base_sha: "a".into(),
                    head_sha: "b".into(),
                    brief: String::new(),
                    priority: MergePriority::Subagent,
                    fixes: None,
                    evidence: "enqueued".into(),
                },
                "test",
                gate::now_ms(),
            )
            .unwrap();
        store.review_row(id).unwrap().unwrap()
    }

    /// The limit a dead reviewer left in its row is read back, with its reset - and a row that
    /// holds no limit, or one already lifted, says nothing.
    #[test]
    fn a_dead_reviewers_limit_is_read_off_its_own_row() {
        let (store, path) = store_with("read");
        park_the_session(
            &store,
            "s-q-reviewer",
            "glm-coding/glm-5.3",
            gate::now_ms() + 3_600_000,
        );
        park_the_session(
            &store,
            "s-q-week",
            "glm-coding/glm-5.3",
            gate::now_ms() + 7 * 86_400_000,
        );
        let limit = the_reviewers_limit(&store, "s-q-reviewer", gate::now_ms()).expect("the park");
        assert_eq!(limit.model, "glm-coding/glm-5.3");
        assert!(limit.reset_ms > gate::now_ms());
        // A bounded hold: the provider's own reset when it is near, and a step at most
        // `LONGEST_HOLD_MS` long when it is far off.
        let hold = limit.hold_ms(gate::now_ms());
        assert!(
            (3_590_000..=3_600_000).contains(&hold),
            "an hour's reset is waited out in one step: {hold}"
        );
        let week = the_reviewers_limit(&store, "s-q-week", gate::now_ms()).expect("the park");
        assert_eq!(week.hold_ms(gate::now_ms()), LONGEST_HOLD_MS);
        // A session that was never limited, and one whose reset has passed.
        assert_eq!(the_reviewers_limit(&store, "s-never", gate::now_ms()), None);
        let past = gate::now_ms().saturating_sub(60_000);
        park_the_session(&store, "s-q-past", "glm-coding/glm-5.3", past);
        assert_eq!(
            the_reviewers_limit(&store, "s-q-past", gate::now_ms()),
            None
        );
        drop(store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The wait is re-read on a later pass by the row's own reviewer, and a row held by anything
    /// but a limit clause is not a limit wait.
    #[test]
    fn a_waiting_row_is_asked_again_whether_its_limit_stands() {
        let (store, path) = store_with("wait");
        row(&store, "r-w", "/repo/w");
        park_the_session(
            &store,
            "s-q-2",
            "deepseek/deepseek-v4",
            gate::now_ms() + 600_000,
        );
        store
            .move_review(
                "r-w",
                letibot_tokencore::store::ReviewState::Waiting,
                letibot_tokencore::store::ReviewState::Waiting,
                &letibot_tokencore::store::Move::new("test", "the reviewer is limited")
                    .set("reviewer", "s-q-2")
                    .set(
                        "failure",
                        format!("{WAITING_FOR_LIMIT}: deepseek is limited"),
                    ),
                gate::now_ms(),
            )
            .unwrap();
        let mut r = store.review_row("r-w").unwrap().unwrap();
        assert!(is_a_limit_wait(&r), "{}", r.failure);
        let limit = the_limit_it_waits_for(&store, &r, gate::now_ms()).expect("still limited");
        assert_eq!(limit.model, "deepseek/deepseek-v4");
        // The same row with a capacity clause is not this wait.
        store
            .move_review(
                "r-w",
                letibot_tokencore::store::ReviewState::Waiting,
                letibot_tokencore::store::ReviewState::Waiting,
                &letibot_tokencore::store::Move::new("test", "no slot").set(
                    "failure",
                    format!("{}: 4 of 4 slots", super::super::capacity::WAITING_FOR_SLOT),
                ),
                gate::now_ms(),
            )
            .unwrap();
        r = store.review_row("r-w").unwrap().unwrap();
        assert!(!is_a_limit_wait(&r));
        assert_eq!(the_limit_it_waits_for(&store, &r, gate::now_ms()), None);
        drop(store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
