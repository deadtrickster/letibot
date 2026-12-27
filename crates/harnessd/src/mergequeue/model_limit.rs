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

/// The clause a review waiting on a CLAUDE reviewer's limit leads with. It is the same move - no
/// attempt, held to the provider's instant - behind a different lift: a letibot reviewer's limit is
/// a fact in its session ROW and a door can be asked about it, and a Claude run is a process with
/// neither, so [`super::serve`]'s lift check leaves this one to the row's own not-before time.
pub const WAITING_FOR_CLAUDE_LIMIT: &str = "waiting for its Claude reviewer's usage limit to lift";

/// The clause a review waits under after a quota-class provider loss - a spent account or plan,
/// or a quota refusal that named no reset. It is not an attempt and must not block the branch.
pub const WAITING_FOR_QUOTA: &str = "waiting for the provider's quota to return";

/// How long a review waits before asking a quota-class refusal again.
pub const QUOTA_RETRY_MS: u64 = 15 * 60 * 1000;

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
        bounded_hold(self.reset_ms, now_ms)
    }
}

/// [`ModelLimit::hold_ms`] for a caller that has the instant and no model to name - a Claude run's
/// words carry the reset and nothing else.
pub fn bounded_hold(reset_ms: u64, now_ms: u64) -> u64 {
    reset_ms.saturating_sub(now_ms).min(LONGEST_HOLD_MS)
}

/// The limit the reviewer child died under, read off the row IT wrote: the one place a reader can
/// ask what a session that already ended was limited by, and ask AGAIN later - the failure's words
/// say only what the park said at the time. `None` when nothing is in force now.
pub fn the_reviewers_limit(store: &Store, reviewer: &str, now_ms: u64) -> Option<ModelLimit> {
    let (model, reset_ms) = crate::harness::limit::the_limit_in_the_row(store, reviewer, now_ms)?;
    Some(ModelLimit { model, reset_ms })
}

/// The park a still-running reviewer's own session row carries, when it is parked now.
pub fn the_parked_limit(store: &Store, reviewer: &str, now_ms: u64) -> Option<ModelLimit> {
    let (model, reset_ms) = crate::harness::limit::the_park_in_the_row(store, reviewer, now_ms)?;
    Some(ModelLimit { model, reset_ms })
}

/// Is this waiting row held by a model-limit wait? The clause is the whole answer, and it is what
/// the row carries rather than what a reader has to remember about it.
pub fn is_a_limit_wait(r: &ReviewRow) -> bool {
    is_a_limit_clause(&r.failure)
}

/// Is this the words of a quota-class wait - not a limit wait, and not a counted attempt.
pub fn is_quota_clause(why: &str) -> bool {
    why.starts_with(WAITING_FOR_QUOTA)
}

/// Is this failure the provider's quota rather than the branch's? A spent account, a plan that
/// expired, a model outside the plan, a bare quota refusal, or a 429 limit without a reset row
/// are losses that judged nothing and must not count toward the three-attempt block.
pub fn is_quota_class_loss(why: &str) -> bool {
    use letibot_http::retry::Policy;
    if Policy::states_a_refusal(why) || letibot_http::zai::limit(why).is_some() {
        return true;
    }
    let lower = why.to_ascii_lowercase();
    if lower.contains("http 402") || lower.contains("payment required") {
        return true;
    }
    lower.contains("exceeded_current_quota")
        || lower.contains("insufficient quota")
        || lower.contains("quota exceeded")
        || lower.contains("quota exhausted")
        || lower.contains("usage limit exhausted")
        || lower.contains("weekly/monthly limit")
        || (lower.contains("http 429")
            && (lower.contains("quota")
                || lower.contains("usage limit")
                || lower.contains("rate limit")
                || lower.contains("limit reached")))
}

/// [`is_a_limit_wait`] on the words themselves, for a reader holding a transition's `why`.
pub fn is_a_limit_clause(why: &str) -> bool {
    why.starts_with(WAITING_FOR_LIMIT) || why.starts_with(WAITING_FOR_CLAUDE_LIMIT)
}

/// Is this the wait a PROCESS reviewer leaves - one nothing can be asked about, so its lift is the
/// instant its own run named and no other reader's question.
pub fn is_a_claude_wait(r: &ReviewRow) -> bool {
    r.failure.starts_with(WAITING_FOR_CLAUDE_LIMIT)
}

/// The instant a Claude run's own words name, Unix millis, or `None` when they name none.
///
/// The CLI prints a spent window as `Claude AI usage limit reached|<epoch seconds>` - the number
/// after the bar IS the reset, and it reaches this reader verbatim because `claude::read_stdout`
/// copies a failed run's `result` into the queue's failure text. A run that names a wall clock
/// instead goes through [`letibot_http::reset::from_prose`], the same reader a letibot session's
/// 429 goes through. An instant already past is not a wait: the window is over, and the run's
/// death is the attempt.
pub fn reset_in_run_words(why: &str, now_ms: u64) -> Option<u64> {
    if why.to_ascii_lowercase().contains("limit reached")
        && let Some(at) = epoch_after_a_bar(why)
    {
        return (at > now_ms).then_some(at);
    }
    let at = letibot_http::reset::from_prose(why, now_ms)?;
    (at > now_ms).then_some(at)
}

/// The reset named by a reviewer's own failure words, when the child wrote no limit state row:
/// the same prose reader a session's 429 goes through, without the six-hour ceiling.
pub fn reset_in_failure_words(why: &str, now_ms: u64) -> Option<u64> {
    if why.to_ascii_lowercase().contains("limit reached")
        && let Some(at) = epoch_after_a_bar(why)
    {
        return (at > now_ms).then_some(at);
    }
    let at = letibot_http::reset::from_prose_unbounded(why, now_ms)?;
    (at > now_ms).then_some(at)
}

/// `<words>|<epoch seconds>`: nine to twelve digits straight after a bar, which is the CLI's own
/// spelling and not a number a sentence carries by accident. Seconds, not millis.
fn epoch_after_a_bar(why: &str) -> Option<u64> {
    why.split('|').skip(1).find_map(|after| {
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if !(9..=12).contains(&digits.len()) {
            return None;
        }
        digits.parse::<u64>().ok().map(|s| s.saturating_mul(1000))
    })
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
        let dir = letibot_testenv::temp_dir()
            .join(format!("letibot-model-limit-{tag}-{}", std::process::id()));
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

    /// A Claude run names its reset in its own words - the CLI's `|<epoch seconds>` form, or a wall
    /// clock through the reader a letibot 429 already goes through. Words that name no instant, and
    /// an instant already past, are the run's death and not a wait.
    #[test]
    fn a_claude_run_names_its_reset_in_its_own_words() {
        let now = 1_764_650_000_000; // 2025-12-02, so the CLI's own numbers are still ahead
        let reset_s = 1_764_660_000u64;
        let said = format!(
            "the reviewer `claude-r-1-1` (claude in the tree) ended (exit 1) and the run says it \
             failed: Claude AI usage limit reached|{reset_s}"
        );
        assert_eq!(
            reset_in_run_words(&said, now),
            Some(reset_s * 1000),
            "the number after the bar IS the reset"
        );
        let prose = "the run says it failed: your limit will reset at 2025-12-02 12:00:00";
        let at = reset_in_run_words(prose, now).expect("the clock the prose names");
        assert!(
            at > now && at <= now + LONGEST_HOLD_MS,
            "bounded, and ahead: {at}"
        );
        for nothing in [
            "the run printed no JSON result at all (0 bytes)",
            "the run says it failed: Claude AI usage limit reached|1700000000",
            "the run says it failed, and names no bar: 1764660000",
        ] {
            assert_eq!(reset_in_run_words(nothing, now), None, "{nothing}");
        }
    }

    /// The clause a process reviewer's wait carries is a limit wait to every reader that holds a row
    /// by one, and `is_a_claude_wait` is what tells the lift check to leave it alone.
    #[test]
    fn a_claude_wait_is_a_limit_wait_with_its_own_clause() {
        let (store, path) = store_with("claude-clause");
        row(&store, "r-c", "/repo/c");
        store
            .move_review(
                "r-c",
                letibot_tokencore::store::ReviewState::Waiting,
                letibot_tokencore::store::ReviewState::Waiting,
                &letibot_tokencore::store::Move::new("test", "the run's window")
                    .set("reviewer", "claude-r-c-1")
                    .set(
                        "failure",
                        format!("{WAITING_FOR_CLAUDE_LIMIT}: resets at 21:02:27 UTC"),
                    )
                    .set("deadline_ms", gate::now_ms() + 600_000),
                gate::now_ms(),
            )
            .unwrap();
        let r = store.review_row("r-c").unwrap().unwrap();
        assert!(
            is_a_limit_wait(&r),
            "held like any limit wait: {}",
            r.failure
        );
        assert!(is_a_claude_wait(&r));
        assert!(is_a_limit_clause(&r.failure));
        assert!(
            super::super::capacity::held_until(&r.failure, r.deadline_ms, gate::now_ms()),
            "and the claim path leaves it alone until its instant"
        );
        // There is no session row behind `claude-r-c-1`, which is exactly why the clause is its own.
        assert_eq!(the_limit_it_waits_for(&store, &r, gate::now_ms()), None);
        drop(store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
