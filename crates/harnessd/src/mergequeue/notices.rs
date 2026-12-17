//! What a project's model is told when its target is in trouble - the words
//! `Harness::queue_emergency_notices` puts in front of a root session's model, once per red
//! tip or parked row. The failing step and the end of its output come FIRST

use letibot_tokencore::store::{
    MergeGateOutcome, MergeGateStep, MergeRow, MergeState, ReviewKind, ReviewRow, ReviewState,
    TargetHealth,
};

use super::setup::GATE_SETUP_FAILED;

/// The lines of a failing step's output a message carries.
pub const TAIL_LINES: usize = 30;

/// The step that did not pass, numbered from 1, and the end of its output.
pub fn failing_step(steps: &[MergeGateStep]) -> Option<(usize, usize, &MergeGateStep, String)> {
    let i = steps.iter().position(|s| {
        matches!(
            s.outcome,
            MergeGateOutcome::Failed | MergeGateOutcome::TimedOut | MergeGateOutcome::Killed
        )
    })?;
    let s = &steps[i];
    let output = super::gate::for_the_model(&s.output);
    let lines: Vec<&str> = output.lines().collect();
    let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    Some((i + 1, steps.len(), s, tail))
}

fn step_and_tail(h: &TargetHealth) -> String {
    match failing_step(&h.gate_steps) {
        Some((n, of, s, tail)) => format!(
            "The failing step is {n} of {of}, `{}`. The end of its output:\n\n```\n{}\n```",
            s.command,
            if tail.trim().is_empty() {
                "(it printed nothing)"
            } else {
                tail.as_str()
            }
        ),
        None => format!(
            "The queue's words:\n\n```\n{}\n```",
            super::gate::for_the_model(&h.evidence)
        ),
    }
}

const TOOL_WAYS: &str = "See `queue` action: \"status\" for both queues and the gate's \
     evidence, and regate once the cause is gone.";

/// The hub warning for a tip the gate's own setup kept it from judging (`gate_setup_failed`), raised by
/// `RepoQueue` beside the session notice [`health`] writes. `key` is the repository's queue key. The
/// TUI's red card reads it as one line; its shape is pinned by the fixture test below.
pub fn gate_setup_failed(h: &TargetHealth, key: &str) -> String {
    format!(
        "`{}` at {} in {} is UNJUDGED, not red: {}. Nothing lands on it until its gate can judge \
         it — fix the gate (or the project's `[queue] target`), then `/queue regate {}`.",
        h.target,
        h.sha,
        key,
        h.evidence
            .lines()
            .next()
            .unwrap_or_default()
            .trim_end_matches('.'),
        h.target
    )
}

/// The hub warning for a tip whose gate step was killed before it judged the code (`gate_killed`) - at
/// the gate's memory cap, or by a signal. The same shape as [`gate_setup_failed`], the evidence's first
/// line saying which.
pub fn gate_killed(h: &TargetHealth, key: &str) -> String {
    format!(
        "`{}` at {} in {} is UNJUDGED, not red: {}. Nothing lands on it until its gate can judge \
         it — then `/queue regate {}`.",
        h.target,
        h.sha,
        key,
        h.evidence
            .lines()
            .next()
            .unwrap_or_default()
            .trim_end_matches('.'),
        h.target
    )
}

/// `target_red` (`RepoQueue::target_went_red`): the emergency, on the repository's hubs. `again` when
/// the same tip was green in between. A red target halts both queues, and the sentence says so.
pub fn target_red_warning(h: &TargetHealth, key: &str, again: bool) -> String {
    format!(
        "EMERGENCY: `{}` is RED{} at {} in {}. The merge queue lands nothing until it is green \
         again (a fix branch excepted); the red tip is first in review; no other review of it \
         starts and approved branches go back to review; enqueueing goes on. {}",
        h.target,
        if again { " again" } else { "" },
        h.sha,
        key,
        h.evidence
    )
}

/// `target_green` (`RepoQueue::target_is_green`): an alarm about the target stood, and it is over -
/// said once per red→green, where the alarm was.
pub fn green_again(h: &TargetHealth, key: &str) -> String {
    format!(
        "`{}` is green again at {} in {}: the merge queue lands again, and the reviews it held \
         go on.",
        h.target, h.sha, key
    )
}

/// `target_timed_out`: the target's gate ran past its deadline.
pub fn target_timed_out(h: &TargetHealth, key: &str) -> String {
    format!(
        "`{}` at {} in {} is UNJUDGED: its gate TIMED OUT ({}). Nothing lands on it until it is \
         gated again — `/queue regate {}`.",
        h.target,
        h.sha,
        key,
        first_line(&h.evidence),
        h.target
    )
}

/// `target_unjudged`: the gate could not be read, the landing tree could not be made ready
/// or a step could not run - nothing about the code was judged. Two causes, and the
/// sentence has to say which.
pub fn target_unjudged(h: &TargetHealth, key: &str) -> String {
    if h.evidence.starts_with(&super::serve::machine_unjudged()) {
        return format!(
            "`{}` at {} in {} is UNJUDGED, not red: {}. Nothing was judged about the code and the \
             queue is NOT halted by it. This machine cannot run the gate as written, so the tip \
             is not gated again here until it moves or `/queue regate {}`.",
            h.target,
            h.sha,
            key,
            first_line(&h.evidence),
            h.target
        );
    }
    if h.evidence.starts_with(super::serve::UNJUDGED_RETRY) {
        return format!(
            "`{}` at {} in {} is UNJUDGED, not red: {}. Nothing was judged about the code and the \
             queue is NOT halted by it — it is gated again by itself on a later pass, so there is \
             nothing to do; `/queue regate {}` only makes that sooner.",
            h.target,
            h.sha,
            key,
            first_line(&h.evidence),
            h.target
        );
    }
    format!(
        "`{}` at {} in {} is UNJUDGED, not red: {}. Nothing lands on it until it is gated again — \
         once the cause is gone, `/queue regate {}`.",
        h.target,
        h.sha,
        key,
        first_line(&h.evidence),
        h.target
    )
}

/// `target_missing`: the branch the queue is set to land on is not in the repository - the
/// `[queue] target` names one that was never made, or the one the rows name is gone. Nothing can be
/// judged for it, so nothing lands and the rows wait.
pub fn target_missing(h: &TargetHealth, key: &str) -> String {
    format!(
        "`{}` is not a branch in {}, so nothing is judged for it and nothing lands on it. Branches \
         waiting for it stay in the queue until it exists: fix the branch the project lands on \
         (`[queue] target` in its leticode.toml), or create `{}`.",
        h.target, key, h.target
    )
}

/// `merge_conflict`: an approved branch does not rebase onto the target.
pub fn merge_conflict(m: &MergeRow, why: &str) -> String {
    format!(
        "{why}. Nothing lands it: rebase `{}` onto `{}` (or resolve it on the branch) and commit; \
         the new head goes back to review. `/queue rm {}` withdraws it.",
        m.branch, m.target, m.id
    )
}

/// `merge_failed`: an approved branch's landing gate failed - the branch is bad on the target's tip.
pub fn merge_failed(m: &MergeRow, words: &str) -> String {
    format!(
        "the landing gate of `{}` (`{}`) FAILED on `{}`, so it did not land: {}. Fix the branch \
         and commit; the new head goes back to review.",
        m.branch,
        m.id,
        m.target,
        first_line(words)
    )
}

/// A branch row's landing gate killed at its memory cap - it ran and was killed; the verb that gates a
/// branch row again is `restart`.
pub fn merge_gate_killed(m: &MergeRow, words: &str) -> String {
    format!(
        "the landing gate of `{}` was KILLED at its memory cap, so it is unjudged and parked: {}. \
         Raise `[memory] gate` in providers.toml, then `/queue restart {}` gates it again.",
        m.branch,
        first_line(words),
        m.id
    )
}

/// The row a session gets when its landed branch is reverted: the full gate judged the target red,
/// the bisection found this landing, and the failing step's own end is what it has to act on.
pub fn revert_told(
    target: &str,
    tip: &str,
    commit: &str,
    subject: &str,
    step: &str,
    steps: &[MergeGateStep],
    why: &str,
) -> String {
    let tail = match failing_step(steps) {
        Some((n, of, s, tail)) => format!(
            "The `{target}` full gate failed at {tip} and the step that failed is {n} of {of}, \
             `{}`. The end of its output:\n\n```\n{}\n```",
            s.command,
            if tail.trim().is_empty() {
                "(it printed nothing)"
            } else {
                tail.trim_end()
            }
        ),
        None => format!("The `{target}` full gate failed at `{step}` at {tip}."),
    };
    format!(
        "[queue] your landing `{subject}` ({}) was REVERTED from `{target}`: the full gate judged \
         it the first landing that broke the target.\n\n{why}\n\n{tail}",
        super::capacity::short(commit)
    )
}

/// The landing states nobody moves out of without the row's own session or a person: entering one
/// wakes the root of the tree that enqueued the branch, once per entry.
pub fn wakes_owner(m: MergeState) -> bool {
    matches!(
        m,
        MergeState::LandedLocal
            | MergeState::Conflict
            | MergeState::Failed
            | MergeState::TimedOut
            | MergeState::Blocked
    )
}

/// One row for a landing that stopped: which row, its state, the queue's evidence and the next step.
pub fn landing_stuck(m: &MergeRow) -> String {
    let next = match m.state {
        MergeState::LandedLocal => format!(
            "it is on `{}` here and not on origin yet - fix what the evidence names and push `{}` \
             to origin; the queue settles the row `landed` once it finds the commit there",
            m.target, m.target
        ),
        MergeState::Conflict => format!(
            "rebase `{}` onto `{}` and commit - the new head goes back to review",
            m.branch, m.target
        ),
        MergeState::Failed => "fix the branch and commit - the new head goes back to review".into(),
        _ => format!(
            "fix the cause the evidence names, then `/queue restart {}`",
            m.id
        ),
    };
    let evidence = super::gate::for_the_model(&m.evidence);
    let evidence = evidence
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    format!(
        "[queue stuck] landing `{}` of `{}` onto `{}` is {}. Evidence: {}. Next: {}. `/queue rm {}` \
         withdraws it.",
        m.id,
        m.branch,
        m.target,
        m.state.as_str(),
        if evidence.is_empty() {
            "(none recorded)"
        } else {
            evidence.as_str()
        },
        next,
        m.id
    )
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or_default().trim_end_matches('.')
}

/// The target's own trouble - red, timed out, or unjudged because the gate's setup failed.
pub fn health(h: &TargetHealth) -> String {
    use letibot_tokencore::store::HealthState as H;
    let at = format!(
        "`{}` at {} in {}",
        h.target,
        h.sha.chars().take(12).collect::<String>(),
        h.repository
    );
    let mut first = step_and_tail(h);
    // The landing tree's missing gitignored inputs, when the gate's failure named them
    // (`carry::hint`): firecode's red was `images/` and `vendor/` absent, not the code.
    if let Some(lacks) = super::carry::hint_in(&h.evidence) {
        first.push_str("\n\n");
        first.push_str(lacks);
    }
    match h.state {
        H::Blocked if h.evidence.starts_with(super::gate::GATE_KILLED) => format!(
            "The merge queue CANNOT JUDGE {at}: {}.\n\n{first}\n\nThis is not the code being red \
             — the gate's step was killed before it judged anything — but nothing lands on `{}` \
             until it is gated again. If it was the memory cap, that is the operator's to raise: tell them, and \
             regate once they have. \
             {TOOL_WAYS}",
            h.evidence
                .lines()
                .next()
                .unwrap_or_default()
                .trim_end_matches('.'),
            h.target,
        ),
        H::Blocked if h.evidence.starts_with(GATE_SETUP_FAILED) => format!(
            "The merge queue CANNOT JUDGE {at}: {}.\n\n{first}\n\nThis is not the code being red \
             — the gate never got to judge it — but nothing lands on `{}` until it does. Fix the \
             gate (the `Merge gate` section of AGENTS.md on `{}`, or the script it runs), then \
             gate the tip again. {TOOL_WAYS}",
            h.evidence
                .lines()
                .next()
                .unwrap_or_default()
                .trim_end_matches('.'),
            h.target,
            h.target,
        ),
        H::TimedOut => format!(
            "The merge queue's gate of {at} TIMED OUT, so the tip is unjudged and nothing lands \
             on `{}`.\n\n{first}\n\n{TOOL_WAYS}",
            h.target
        ),
        _ => {
            // The id `RepoQueue::target_went_red` gives the red tip's review.
            let review = format!(
                " (`red-{}-{}`)",
                h.target.replace('/', "-"),
                h.sha.chars().take(12).collect::<String>()
            );
            format!(
                "EMERGENCY — {at} is RED: its own merge gate fails there.\n\n{first}\n\nNothing \
                 lands on `{target}` until it is green again (only a branch opened to fix it \
                 does), no other review of it starts, and branches already approved go back to \
                 review. The red tip is first in the review queue{review}; a reviewer looks for \
                 what in `{target}`'s history broke it — a reviewer and a fix branch are automatic, so you need \
                  do nothing unless you know what broke it. {TOOL_WAYS}",
                target = h.target,
            )
        }
    }
}

/// A row parked for a person - a review that cannot run, or a reviewer that cannot decide.
pub fn parked(r: &ReviewRow) -> String {
    let reasons = if r.reasons.is_empty() {
        "it gave no reasons".to_string()
    } else {
        r.reasons.join("; ")
    };
    let failure = if r.failure.trim().is_empty() {
        r.evidence.as_str()
    } else {
        r.failure.as_str()
    };
    match (r.kind, r.state) {
        (ReviewKind::Target, ReviewState::Blocked) => format!(
            "The review of `{target}`'s red tip {head} (`{id}`) is BLOCKED: {failure}\n\nNothing \
             reviews it until somebody acts. `queue` with `action: \"restart\"` and `id: \"{id}\"` \
             asks again; if `{target}` has been rewritten past {head} the row is superseded by \
             itself, and a stale one can be withdrawn (`\"withdraw\"`). Once the cause of the red \
             is gone, `\"regate\"` gates the tip again.",
            target = r.target,
            head = r.head_sha,
            id = r.id,
        ),
        (ReviewKind::Target, _) => format!(
            "The reviewer of `{target}`'s red tip {head} (`{id}`) could not decide: {reasons}. The \
             operator is asked. If you can tell what broke `{target}`, say so with the evidence; \
             once the cause is gone, `queue` with `action: \"regate\"` gates the tip again.",
            target = r.target,
            head = r.head_sha,
            id = r.id,
        ),
        (ReviewKind::Branch, ReviewState::Blocked) => format!(
            "The review of `{branch}` (`{id}`), a branch of your tree, is BLOCKED and nothing \
             lands it: {failure}\n\n`queue` with `action: \"restart\"` and `id: \"{id}\"` asks a \
             reviewer again; the operator's `/queue approve {id}` approves it over the reviewer \
             (the merge gate still runs) — that verb is the operator's, not yours.",
            branch = r.branch,
            id = r.id,
        ),
        (ReviewKind::Branch, _) => format!(
            "The reviewer of `{branch}` (`{id}`), a branch of your tree, could not decide: \
             {reasons}. The operator is asked (`/queue approve {id}` or `/queue veto {id} WHY`, both \
              theirs, not yours). \
             If you can answer what the reviewer could not tell, do it in the branch: a new head \
             goes back to review by itself.",
            branch = r.branch,
            id = r.id,
        ),
    }
}

/// What stopped one entry. The arms are opposite instructions about a branch, so a group never
/// folds two of them together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// Handed to this project to gate and land itself ([`handed_over`]).
    HandedOver,
    /// A branch's review could not run ([`parked`], `Blocked`).
    BranchBlocked,
    /// A branch's reviewer could not decide ([`parked`], `CannotDecide`).
    BranchNeedsHuman,
    /// A target's red tip could not be reviewed.
    TargetBlocked,
    /// A target's red tip's reviewer could not decide.
    TargetNeedsHuman,
}

pub fn trouble_of(r: &ReviewRow) -> Trouble {
    match (r.kind, r.state) {
        (ReviewKind::Branch, ReviewState::Blocked) => {
            if r.evidence.starts_with(super::HANDED_TO_PROJECT) {
                Trouble::HandedOver
            } else {
                Trouble::BranchBlocked
            }
        }
        (ReviewKind::Branch, _) => Trouble::BranchNeedsHuman,
        (ReviewKind::Target, ReviewState::Blocked) => Trouble::TargetBlocked,
        (ReviewKind::Target, _) => Trouble::TargetNeedsHuman,
    }
}

fn sentence_of(trouble: Trouble, r: &ReviewRow) -> String {
    match trouble {
        Trouble::HandedOver => handed_over(r),
        _ => parked(r),
    }
}

/// The row's own reason with its names replaced by `…`: `attempts_spent` embeds the head, so rows
/// of one refusal differ only in names. A target's `branch` is `main` and is not stripped.
fn cause_of(r: &ReviewRow) -> String {
    let trouble = trouble_of(r);
    let mut reason = if r.failure.trim().is_empty() {
        r.evidence.clone()
    } else {
        r.failure.clone()
    };
    // "could not decide" is the same failure for every branch; the deciding sentence is the cause.
    if matches!(
        trouble,
        Trouble::BranchNeedsHuman | Trouble::TargetNeedsHuman
    ) {
        let decisive = super::capacity::decisive_reason(&r.reasons);
        if !decisive.is_empty() {
            reason = decisive;
        }
    }
    let mut names = vec![
        r.id.clone(),
        letibot_sessionlog::registry::short_id(&r.id),
        r.head_sha.chars().take(7).collect::<String>(),
        r.head_sha.clone(),
    ];
    if r.kind == ReviewKind::Branch {
        names.push(r.branch.clone());
    }
    if let Some(wt) = &r.worktree {
        names.push(wt.clone());
    }
    // Longest first: a short id is a substring of the full one.
    names.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    for name in names {
        if name.trim().is_empty() {
            continue;
        }
        reason = reason.replace(&name, "…");
    }
    reason.trim().to_string()
}

/// One message of [`fold`] and the oldest entry it is about.
pub struct Folded<'a> {
    pub first: &'a ReviewRow,
    pub text: String,
}

/// The entries a pass owes a session, one message per cause, in the order given. A cause with one
/// entry keeps its own paragraph. Target rows group per repository, so a mute hint fits the group.
pub fn fold<'a>(owed: &[(Trouble, &'a ReviewRow)]) -> Vec<Folded<'a>> {
    type Key = (Trouble, String, String);
    let mut groups: Vec<(Key, Vec<&'a ReviewRow>)> = Vec::new();
    for &(trouble, r) in owed {
        let repo = match r.kind {
            ReviewKind::Target => r.repository.clone(),
            ReviewKind::Branch => String::new(),
        };
        let key = (trouble, repo, cause_of(r));
        match groups.iter().position(|(k, _)| *k == key) {
            Some(at) => groups[at].1.push(r),
            None => groups.push((key, vec![r])),
        }
    }
    groups
        .into_iter()
        .map(|((trouble, _, cause), rows)| Folded {
            first: rows[0],
            text: match rows.as_slice() {
                [one] => sentence_of(trouble, one),
                many => group_message(trouble, &cause, many),
            },
        })
        .collect()
}

/// [`fold`]'s messages alone.
pub fn one_per_cause(owed: &[(Trouble, &ReviewRow)]) -> Vec<String> {
    fold(owed).into_iter().map(|f| f.text).collect()
}

/// The reason once, then one line per entry. Every lead starts `The merge queue ` (with the space),
/// which is what the head's card reader keys on.
fn group_message(trouble: Trouble, cause: &str, rows: &[&ReviewRow]) -> String {
    let n = rows.len();
    let list = rows
        .iter()
        .map(|r| entry_line(trouble, r))
        .collect::<Vec<_>>()
        .join("\n");
    let (lead, ways) = match trouble {
        Trouble::HandedOver => (
            format!(
                "The merge queue cannot get a verdict on {n} branches, and they are ONE CAUSE, \
                 said once:\n\n{cause}"
            ),
            "This project merges such branches via its main session (`[queue] merge_via_session`), \
             so they are yours. Exception to the queue rule: run each target's merge gate (the \
             `Merge gate` section of its AGENTS.md) in the branch's worktree, and land it on its \
             target yourself if it is green - the queue sees the landing and withdraws the row. Or \
             ask the operator with `ask_user_question` whether to `/queue approve ID` instead.",
        ),
        Trouble::BranchBlocked => (
            format!(
                "The merge queue could not review {n} branches, and they are ONE CAUSE, said \
                 once:\n\n{cause}"
            ),
            "Nothing judged any of them, and nothing lands them until somebody acts. `queue` with \
             `action: \"restart\"` and the row's `id` asks a reviewer again; the operator's \
             `/queue approve ID` approves one over the reviewer (the merge gate still runs) - that \
             verb is the operator's, not yours.",
        ),
        Trouble::BranchNeedsHuman => (
            format!(
                "The merge queue could not get a decision on {n} branches, for ONE CAUSE, said \
                 once:\n\n{cause}"
            ),
            "The operator is asked about each (`/queue approve ID` or `/queue veto ID WHY`, both \
             theirs, not yours). If you can answer what the reviewer could not tell, do it in the \
             branch: a new head goes back to review by itself.",
        ),
        Trouble::TargetBlocked => (
            format!(
                "The merge queue could not review {n} red tips, and they are ONE CAUSE, said \
                 once:\n\n{cause}"
            ),
            "Nothing reviews them until somebody acts. `queue` with `action: \"restart\"` and the \
             row's `id` asks again, and a stale row can be withdrawn (`\"withdraw\"`). Once the \
             cause of the red is gone, `\"regate\"` gates the tip again.",
        ),
        Trouble::TargetNeedsHuman => (
            format!(
                "The merge queue could not get a decision on {n} red tips, for ONE CAUSE, said \
                 once:\n\n{cause}"
            ),
            "The operator is asked. If you can tell what broke the target, say so with the \
             evidence; once the cause is gone, `queue` with `action: \"regate\"` gates the tip \
             again.",
        ),
    };
    format!(
        "{lead}\n\n{ways}\n\nThe {n} entries:\n{list}\n\nEach entry's full sentence is on its row, \
         in the queue's overlay and in `queue status`."
    )
}

/// Short id, branch, worktree and the one verb that disposes of the entry. The verb carries the
/// full id, which is what the daemon resolves.
fn entry_line(trouble: Trouble, r: &ReviewRow) -> String {
    let verb = match trouble {
        Trouble::HandedOver | Trouble::BranchNeedsHuman | Trouble::TargetNeedsHuman => {
            format!("`/queue approve {}`", r.id)
        }
        Trouble::BranchBlocked | Trouble::TargetBlocked => {
            format!("`/queue restart {}`", r.id)
        }
    };
    format!(
        "  * `{short}` `{branch}` - {tree} - {verb}",
        short = letibot_sessionlog::registry::short_id(&r.id),
        branch = r.branch,
        tree = r.worktree.as_deref().unwrap_or("its worktree"),
    )
}

/// `stuck_census` - the count and the age, on the daemon's idle pass (`mergequeue::stuck`
/// `Harness::stuck_census`, `Sessions::deliver_due_censuses`). Every other sentence here is
/// about ONE row and says so when that row MOVES.
pub fn stuck_census(c: &super::stuck::Stuck, now_ms: u64) -> String {
    format!(
        "[queue stuck] {} row(s) of this project's merge queue are stuck and no pass will move \
         them: {}. The oldest has been there {}. `/queue restart <id>` puts one back in line and \
         `/queue rm <id>` withdraws it; `queue` with `action: \"status\"` names them.",
        c.total,
        c.said(),
        super::stuck::age_words(c.oldest_age_ms(now_ms)),
    )
}

// The rest of what the review queue says about a verdict, moved here from where each was
// built inline (`review`, `serve`, `verbs`, `Harness::handover_notices`) so that one test
// can write the TUI's review-card fixtures from the daemon's own words.

/// The reviewer's reasons, one bullet each, as a refusal lists them.
fn reason_list(reasons: &[String]) -> String {
    reasons
        .iter()
        .map(|x| format!("  - {x}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A refusal, to the child that wrote the branch (`review::deliver_refusal`).
pub fn refused(r: &ReviewRow, reasons: &[String]) -> String {
    let list = reason_list(reasons);
    let wt = r.worktree.as_deref().unwrap_or("its worktree");
    format!(
        "Your branch `{branch}` was REFUSED by the review at {head}, so it does not land. The \
         reviewer's reasons:\n\n{list}\n\nThe branch is still in {wt}. Answer the reasons there \
         and commit: a new head is reviewed again automatically.",
        branch = r.branch,
        head = r.head_sha,
    )
}

/// A refusal, to the root of a child that could not be told (`review::deliver_refusal`); `missed` is why
/// the child was not.
pub fn refused_to_root(r: &ReviewRow, reasons: &[String], child: &str, missed: &str) -> String {
    let list = reason_list(reasons);
    let wt = r.worktree.as_deref().unwrap_or("its worktree");
    format!(
        "The review of `{branch}` — the branch of a child you started (`{child}`), which could \
         not be told ({why}) — REFUSED it at {head}, so it does not land. The reviewer's \
         reasons:\n\n{list}\n\nThe branch is in {wt}, and it is yours to move: answer the \
         reasons there and commit (a new head goes back to review by itself), or ask the \
         operator for `/queue approve {id}` or `/queue rm {id}`.",
        branch = r.branch,
        head = r.head_sha,
        why = missed,
        id = r.id,
    )
}

/// A refusal, to a live session of the branch's workspace when the branch's own tree is
/// dead (`review::deliver_refusal`); `missed` is why the author and its root were not told.
pub fn refused_to_workspace(
    r: &ReviewRow,
    reasons: &[String],
    child: &str,
    workspace: &str,
    missed: &str,
) -> String {
    let list = reason_list(reasons);
    let wt = r.worktree.as_deref().unwrap_or("its worktree");
    format!(
        "The review of `{branch}` — the branch of `{child}`, which could not be told ({why}) — \
         REFUSED it at {head}, so it does not land. It comes to you because the branch's author \
         could not be told and this session is the live one in {workspace}, a session of {repo}. \
         The reviewer's reasons:\n\n{list}\n\nThe branch is in {wt}. Answer the reasons there \
         and commit — a new head is reviewed again automatically — or ask the operator for \
         `/queue approve {id}` or `/queue rm {id}`, which are theirs and not yours.",
        branch = r.branch,
        head = r.head_sha,
        why = missed,
        repo = r.repository,
        id = r.id,
    )
}

/// `refusal_undelivered`: a refusal nobody could be told of (`review::deliver_refusal`).
/// `tried` is every recipient the door attempted, in order, each in the failed party's own
/// words because *told nobody* is a claim that has to carry its evidence.
pub fn refusal_undelivered(r: &ReviewRow, tried: &str) -> String {
    format!(
        "the review of `{}` (`{}`) refused it, and the complaints reached nobody (every session \
         they could have gone to was tried: {}). The verdict stands and is on the row; `/queue \
         restart {}`, `/queue approve {}` or `/queue rm {}`.",
        r.branch, r.id, tried, r.id, r.id, r.id
    )
}

/// `queue_needs_human`: the reviewer could not decide (`review::verdict`). The sentence
/// names the head the sentence the verdict turned on (`decisive`
pub fn needs_human(r: &ReviewRow, by: &str, decisive: &str, heads: &[String]) -> String {
    let short = |s: &str| s.chars().take(7).collect::<String>();
    let decisive = if decisive.is_empty() {
        "it gave no reasons"
    } else {
        decisive
    };
    let times = if heads.len() > 1 {
        format!(
            " That is {} × could not decide on this branch (at {}); every one was a verdict, \
             none a review that failed to run.",
            heads.len(),
            heads
                .iter()
                .map(|h| short(h))
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        String::new()
    };
    match r.kind {
        ReviewKind::Branch => format!(
            "the review of `{branch}` (`{id}`) stops for a person: the reviewer could not decide at \
             {head} — \"{decisive}\" ({by}; every reason is on the row).{times} What the operator \
             can do: `/queue approve {id}` approves it over the reviewer at its head now (the \
             merge gate still runs); `/queue veto {id} WHY` sends it back to its author with your \
             words; `/queue rm {id}` withdraws it. A changed ask is answered on the branch: a new \
             head goes back to review by itself.",
            branch = r.branch,
            id = r.id,
            head = short(&r.head_sha),
        ),
        ReviewKind::Target => format!(
            "the review of `{target}`'s red tip (`{id}`) stops for a person: the reviewer could \
             not decide at {head} — \"{decisive}\" ({by}; every reason is on the row).{times} \
             `/queue regate` gates the tip again once the cause is gone; `/queue rm {id}` \
             withdraws the review.",
            target = r.target,
            id = r.id,
            head = short(&r.head_sha),
        ),
    }
}

/// Why a review's attempts ran out, in one sentence a person can act on - the row's
/// `failure` and the heart of [`blocked_after`]: every counted attempt at this head by its
/// gist (`capacity::gist` firecode's `error:` sentence, not its banner), oldest first
pub fn attempts_spent(attempts: u32, head: &str, gists: &[String], placement: bool) -> String {
    let listed = gists
        .iter()
        .enumerate()
        .map(|(i, g)| format!("({}) {g}", i + 1))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "{attempts} attempts to review it at {} ended without a verdict — no reviewer judged \
         the branch: {listed}.{}",
        head.chars().take(7).collect::<String>(),
        if placement {
            " Each was a reviewer that could not be PLACED (its VM did not start), not a \
             judgement of the branch."
        } else {
            ""
        }
    )
}

/// `queue_blocked`: the attempts ran out without a verdict (`review::Pool::attempt_failed`); `spent` is
/// [`attempts_spent`].
pub fn blocked_after(r: &ReviewRow, spent: &str) -> String {
    format!(
        "the review of `{}` (`{}`) is BLOCKED: {spent} `/queue restart {}` asks again; `/queue \
         approve {}` approves it over the reviewer (the merge gate still runs); `/queue rm {}` \
         withdraws it.",
        r.branch, r.id, r.id, r.id, r.id
    )
}

/// A capacity wait's move and `failure` (`review::Pool::wait_for_slot`) - it LEADS with
/// `capacity::WAITING_FOR_SLOT`, which the claim and `capacity::streak` read; `long` is the minutes
/// waited when this refusal is the one that raised [`vm_slots_exhausted`].
pub fn capacity_wait(
    r: &ReviewRow,
    busy: &str,
    delay_min: u64,
    nth: u32,
    long: Option<u64>,
) -> String {
    let mut why = format!(
        "{} for `{}`: {busy} — no attempt is counted; asked again in {delay_min} min (refusal \
         {nth} in a row)",
        super::capacity::WAITING_FOR_SLOT,
        r.branch,
    );
    if let Some(waited) = long {
        why.push_str(&format!(
            "; {} — waiting {waited} min",
            super::capacity::SLOTS_EXHAUSTED
        ));
    }
    why
}

/// `queue_waiting_for_vm` (Routine, once per wait): firecode had no free slot for the reviewer, and the
/// review waits - not blocked, no attempt counted. `busy` is `VmCapacity::busy_line` ("4 of 4 VM slots
/// are busy").
pub fn waiting_for_vm(r: &ReviewRow, busy: &str) -> String {
    format!(
        "the review of `{}` (`{}`) is waiting for a free VM slot: {busy}. It is not blocked and \
         no attempt is counted; it is asked again in 1, 2 and 5 minutes, then every 5, until a \
         slot frees.",
        r.branch, r.id
    )
}

/// `queue_reviewer_limited` (Routine, once per wait): the reviewer's MODEL refused with a usage
/// limit that has a reset, so the review waits for the door instead of spending an attempt.
/// `reset` is the instant in a person's words (`22:36:16 UTC`).
pub fn reviewer_limited(r: &ReviewRow, model: &str, reset: &str) -> String {
    format!(
        "the review of `{}` (`{}`) is waiting for `{}`'s usage limit to lift, which the provider \
         put at {reset}. It is not blocked and no attempt is counted - nothing about the branch \
         was judged; the queue asks the door whether it has room and starts the review again when \
         it says so, or at the reset. `/queue restart {}` starts it now.",
        r.branch, r.id, model, r.id
    )
}

/// The `failure` a review waiting for a model limit carries (`review::Pool::wait_for_limit`) - it
/// LEADS with `model_limit::WAITING_FOR_LIMIT`, which is what `capacity::held_until` holds the row
/// by and what `Pool::blocked_sentence` passes over rather than counting as an attempt.
pub fn limit_wait(r: &ReviewRow, model: &str, reset: &str) -> String {
    format!(
        "{} for `{}`: `{}` is limited until {reset} - the reviewer is parked on a limit until \
         {reset}, and the review waits for the door and is asked again when it says it has room. \
         No attempt is counted, and nothing about the branch was judged.",
        super::model_limit::WAITING_FOR_LIMIT,
        r.branch,
        model,
    )
}

/// The `failure` after a quota-class provider loss: nothing was judged, and the loss does not
/// count toward the attempt block (`review::Pool::wait_for_quota`).
pub fn quota_wait(r: &ReviewRow, why: &str) -> String {
    format!(
        "{} for `{}`: the reviewer's provider refused with a quota-class loss, which judged \
         nothing and is not counted toward the attempt block; the review is tried again after the \
         wait: {}",
        super::model_limit::WAITING_FOR_QUOTA,
        r.branch,
        super::capacity::gist(why),
    )
}

/// The `failure` a review waiting on a CLAUDE reviewer's limit carries - its own clause, because
/// the lift is its own: a process cannot be asked whether the window has opened, so the row is tried
/// again at the instant its run named and not a pass earlier (`model_limit`).
pub fn claude_limit_wait(r: &ReviewRow, reset: &str) -> String {
    format!(
        "{} for `{}`: its reviewer's usage limit resets at {reset}, and a run that ends on it has \
         judged nothing. No attempt is counted; the review is claimed again once that instant has \
         passed.",
        super::model_limit::WAITING_FOR_CLAUDE_LIMIT,
        r.branch,
    )
}

/// The same wait, as the warning a project reads: no door speaks for a Claude run, so nothing asks
/// early and the provider's instant is the whole of the answer.
pub fn claude_reviewer_limited(r: &ReviewRow, reset: &str) -> String {
    format!(
        "the review of `{}` (`{}`) is waiting on its Claude reviewer's usage limit, which the run \
         put at {reset}. It is not blocked and no attempt is counted - nothing about the branch was \
         judged, and the review is claimed again once that instant has passed. `/queue restart {}` \
         starts it now.",
        r.branch, r.id, r.id
    )
}

/// The same wait ending: the door said it has room, or the limit the reviewer's own row wrote has
/// gone. Said on the row, where the wait was said too - a note, not a new state.
pub fn limit_lifted(r: &ReviewRow, model: Option<&str>) -> String {
    match model {
        Some(m) => format!(
            "the usage limit on `{m}` has lifted, so the review of `{}` is claimed again - no \
             attempt was spent waiting for it.",
            r.branch
        ),
        None => format!(
            "the review of `{}` is claimed again: the limit its reviewer died under has lifted, \
             and no attempt was spent waiting for it.",
            r.branch
        ),
    }
}

/// What one move of a row says to the session that owns the branch - the model-facing half of a
/// history a head draws and a model reads none of. `None` for a move that is not news to an author:
/// a verdict has its own door, and so has a red gate or a local-only landing ([`landing_stuck`]).
pub fn lifecycle(
    queue: &str,
    branch: &str,
    t: &letibot_tokencore::store::QueueTransition,
    prev: Option<&letibot_tokencore::store::QueueTransition>,
) -> Option<String> {
    // The wait's own sentence leads with the clause and the sentence that ends it names the limit:
    // both mean one thing to a reader, that it waited for a provider's clock. `prev` is the move
    // before this one, so a review that starts out of a limit says the two are ONE story.
    let out_of_a_limit = prev.is_some_and(|p| {
        p.to_state == "waiting"
            && (super::model_limit::is_a_limit_clause(&p.why) || p.why.contains("usage limit"))
    });
    match (queue, t.from_state.as_deref(), t.to_state.as_str()) {
        // The row's birth: the queue took the branch. An author that enqueued it by hand was
        // answered by the tool and never told what happened after.
        ("review", None, "waiting") => Some(format!(
            "the queue took `{branch}` for review: you will hear when a reviewer starts and when \
             it lands."
        )),
        // The wait, in the queue's own words - which model, until when, and that nothing was
        // judged. It is the transition's `why`, written when the wait was taken.
        ("review", _, "waiting") if super::model_limit::is_a_limit_clause(&t.why) => {
            Some(format!("the queue, about `{branch}`: {}", t.why))
        }
        ("review", _, "reviewing") if out_of_a_limit => Some(format!(
            "a reviewer is on `{branch}` now - the usage limit that held it has lifted."
        )),
        ("review", Some("waiting"), "reviewing") => {
            Some(format!("a reviewer is on `{branch}` now."))
        }
        ("merge", _, "gating") => Some(format!(
            "the gate is running `{branch}` against its target."
        )),
        ("merge", _, "landed") => Some(format!(
            "`{branch}` landed: {}",
            super::capacity::gist(&t.why)
        )),
        _ => None,
    }
}

/// `queue_vm_slots_exhausted` (once, past `capacity::LONG_WAIT_MS`): slots are not freeing
/// on their own `ceiling` is firecode's own `sudo` lines, verbatim, when its refusal had
/// them.
pub fn vm_slots_exhausted(
    r: &ReviewRow,
    waited_min: u64,
    busy: &str,
    ceiling: &[String],
    holders: &[String],
) -> String {
    let ceiling = if ceiling.is_empty() {
        "firecode's refusal names the `sudo ip tuntap add` lines that raise it".to_string()
    } else {
        format!(
            "firecode's own lines raise it, once, in a terminal: {}",
            ceiling
                .iter()
                .map(|l| format!("`{l}`"))
                .collect::<Vec<_>>()
                .join(" then ")
        )
    };
    let mut said = format!(
        "{}: the review of `{}` (`{}`) has waited {waited_min} min for a free VM slot ({busy}). \
         Free a slot (`firecode ps`; a tap keeps carrier while ANY VM holds it, an orphaned one \
         included), or raise the ceiling — {ceiling}. The review keeps waiting and is asked \
         again every 5 minutes; this is said once.",
        super::capacity::SLOTS_EXHAUSTED.to_uppercase(),
        r.branch,
        r.id,
    );
    if !holders.is_empty() {
        said.push_str(" What holds the slots: ");
        said.push_str(
            &holders
                .iter()
                .enumerate()
                .map(|(i, h)| format!("({}) {h}", i + 1))
                .collect::<Vec<_>>()
                .join("; "),
        );
        said.push('.');
    }
    said
}

/// `queue_blocked`: a reviewer that could not start (`review::serve`); `why` already says so, *a reviewer
/// for `BRANCH` could not start: …*.
pub fn reviewer_could_not_start(r: &ReviewRow, why: &str) -> String {
    format!(
        "{why}. The review is BLOCKED (`{}`): `/queue restart {}` asks again, \
         `/queue approve {}` approves it over the reviewer — the merge gate \
         still runs.",
        r.id, r.id, r.id
    )
}

/// `queue_blocked`: a review that cannot run (`RepoQueue::block`).
pub fn review_cannot_run(r: &ReviewRow, why: &str, merge_via_session: bool) -> String {
    format!(
        "the review of `{}` (`{}`) cannot run and is BLOCKED: {why} {}",
        r.branch,
        r.id,
        if merge_via_session {
            "This project merges such a branch via its main session, which is told next."
        } else {
            "Nothing lands it until a person acts: `/queue restart ID` asks again, \
             `/queue approve ID` approves it over the reviewer (the merge gate still \
             runs)."
        }
    )
}

/// A review handed to the project's main session (`Harness::handover_notices`).
pub fn handed_over(r: &ReviewRow) -> String {
    format!(
        "The review queue could not review `{branch}` (row `{id}`): {failure} This project \
         merges such a branch via its main session (`[queue] merge_via_session`), so it is \
         yours: the branch is in {wt}. Exception to the queue rule: run `{target}`'s merge \
         gate (the `Merge gate` section of its AGENTS.md) there, and land it on `{target}` \
         yourself if it is green — the queue sees the landing and withdraws the row. Or ask \
         the operator with `ask_user_question` whether to `/queue approve {id}` instead, \
         which lands it through the queue's own gate.",
        branch = r.branch,
        id = r.id,
        failure = r.failure,
        wt = r.worktree.as_deref().unwrap_or("its worktree"),
        target = r.target,
    )
}

/// The operator's veto, to the child that wrote the branch (`verbs::veto`).
pub fn vetoed(r: &ReviewRow, words: &str) -> String {
    format!(
        "The operator VETOED `{}`: {words}. It does not land. Answer it in the branch \
         and commit; the new head goes back to review by itself.",
        r.branch
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_tokencore::store::HealthState;

    /// The red `main` the operator pasted, as the store holds it: `bin/firecode test` failed at 60bf819c
    /// in firecode, its output cut at the front the way `gate::tail` cuts it and ending with the gate's
    /// memory line.
    fn firecode_red() -> TargetHealth {
        let mut out = String::from("… [12500 byte(s) dropped from the front]\n");
        for i in 0..96 {
            out.push_str(&format!("test scene::tests::case_{i:03} ... ok\n"));
        }
        out.push_str(
            "test scene::tests::frame_matches_golden ... FAILED\n\nfailures:\n\n---- \
             scene::tests::frame_matches_golden stdout ----\nthread \
             'scene::tests::frame_matches_golden' panicked at crates/scene/src/tests.rs:212:5:\n\
             assertion `left == right` failed: frame 14 differs from the golden\n  left: \
             \"d41d8cd98f00b204\"\n right: \"9e107d9d372bb682\"\nnote: run with \
             `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n\nfailures:\n    \
             scene::tests::frame_matches_golden\n\ntest result: FAILED. 96 passed; 1 failed; 0 \
             ignored; 0 measured; 0 filtered out; finished in 4.17s\n\nerror: test failed, to \
             rerun pass `-p firecode-scene --lib`\n[gate memory: peak 1.6 GiB of a 40.9 GiB cap]",
        );
        TargetHealth {
            repository: "/home/dead/Projects/firecode".into(),
            target: "main".into(),
            sha: "60bf819c33425f282d547ffa2df5e2d840a75bef".into(),
            state: HealthState::Red,
            checked_ms: 1,
            evidence: format!("`bin/firecode test` failed:\n{out}"),
            gate_steps: vec![MergeGateStep {
                command: "bin/firecode test".into(),
                outcome: MergeGateOutcome::Failed,
                output: out,
                started_ms: 1,
                elapsed_ms: 61_000,
            }],
        }
    }

    /// A `main` whose gate step was killed at the gate's memory cap - the tip UNJUDGED, not red
    /// (`gate::killed_at_cap_words`), as letibot's own gate was killed building its tests.
    fn letibot_main_killed() -> TargetHealth {
        let output = "warning: `letibot-tui` (lib test) generated 17 warnings\n[gate memory: peak \
                      24.1 GiB of a 24.9 GiB cap — near its cap]";
        TargetHealth {
            repository: "/home/dead/Projects/letibot/letibot".into(),
            target: "main".into(),
            sha: "9562d70c4be1c07d9a2e5f3b8c6d1e0f7a9b2c4d".into(),
            state: HealthState::Blocked,
            checked_ms: 1,
            evidence: super::super::gate::killed_at_cap_words(
                "sh scripts/gate.sh",
                "peak 24.1 GiB of a 24.9 GiB cap",
                "it died with its peak within 5% of the cap",
                128,
            ),
            gate_steps: vec![MergeGateStep {
                command: "sh scripts/gate.sh".into(),
                outcome: MergeGateOutcome::Killed,
                output: output.into(),
                started_ms: 1,
                elapsed_ms: 74_332,
            }],
        }
    }

    /// The TUI's red-card fixtures are what the daemon writes - the session notice [`health`]
    /// says, and the `target_red` warning `RepoQueue::target_went_red` raises (its sentence
    /// spelled here as `serve.rs` spells it).
    #[test]
    fn the_tuis_red_card_fixtures_are_what_the_queue_writes() {
        let h = firecode_red();
        let notice = health(&h);
        let warning = target_red_warning(&h, &h.repository, false);
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tui/src/app/tests/fixtures");
        let killed = letibot_main_killed();
        let killed_notice = health(&killed);
        let killed_warning = gate_killed(&killed, &killed.repository);
        for (name, text) in [
            ("red_main_notice.txt", &notice),
            ("red_main_warning.txt", &warning),
            ("unjudged_main_killed_notice.txt", &killed_notice),
            ("unjudged_main_killed_warning.txt", &killed_warning),
        ] {
            let path = dir.join(name);
            if std::env::var_os("LETIBOT_BLESS_RED_CARD").is_some() {
                std::fs::write(&path, text).unwrap();
            }
            let pinned = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert_eq!(
                text,
                &pinned,
                "the queue no longer writes what the TUI's red card parses ({})",
                path.display()
            );
        }
    }

    /// The review the operator pasted - `agent/panic-groupingsets-join`, whose reviewer could
    /// not decide, parked for a person. The reasons are the reviewer's as the paste shows them
    /// completed.
    #[test]
    fn a_handover_names_its_exception_to_the_queue_rule() {
        let said = handed_over(&groupingsets());
        assert!(said.contains("Exception to the queue rule:"), "{said}");
        assert!(said.contains("`ask_user_question`"), "{said}");
    }

    fn groupingsets() -> ReviewRow {
        ReviewRow {
            id: "s-1789919514688401228-sub-1791743034603570463".into(),
            repository: "/home/dead/Projects/pgmem".into(),
            target: "main".into(),
            kind: ReviewKind::Branch,
            session_id: "s-1789919514688401228-sub-1791743034603570463".into(),
            branch: "agent/panic-groupingsets-join".into(),
            worktree: Some("/home/dead/Projects/pgmem/.worktrees/panic-groupingsets-join".into()),
            base_sha: "4be1c07d9a2e5f3b8c6d1e0f7a9b2c4d6e8f0a1b".into(),
            head_sha: "9d3e5a7c1b2f4e6d8c0a9b7e5f3d1c2b4a6e8f0d".into(),
            brief: "Fix the two panics in GROUPING SETS and in the hash join.".into(),
            priority: letibot_tokencore::store::MergePriority::Subagent,
            fixes: None,
            state: ReviewState::CannotDecide,
            owner: String::new(),
            reviewer: None,
            deadline_ms: None,
            attempts: 0,
            failure: String::new(),
            verdict: Some("needs_human".into()),
            verdict_by: Some("reviewer:s-gatekeeper-sub-17917".into()),
            reviewed_sha: Some("9d3e5a7c1b2f4e6d8c0a9b7e5f3d1c2b4a6e8f0d".into()),
            reviewed_base: None,
            reasons: vec![
                "The two root causes are the right ones and both patches are correct in \
                 themselves. `groupingsets`: an empty grouping set made a zero-width key that the \
                 executor indexed past, and the patch gives the empty set a key of its own"
                    .into(),
                "The guard the brief demands is there. `GROUPING SETS (())` now plans to one \
                 group, and the regression test that panicked on main passes on the branch"
                    .into(),
                "The `join` patch is at the right site. The hash join no longer unwraps a missing \
                 build-side row; it emits the NULL-extended row the outer join asks for"
                    .into(),
                "BUT the ask's acceptance cannot be met on this base, and the branch's own \
                 measurements say it was not met. On main the memory engine cannot hold row \
                 values: COPY FROM STDIN only counts the rows it is given, so the acceptance query \
                 returns zero rows on the branch and on main alike, and a fix cannot be told from \
                 a no-op"
                    .into(),
            ],
            files: vec![],
            commands: vec![],
            evidence: "reviewer:s-gatekeeper-sub-17917 could not decide".into(),
            created_ms: 1,
            state_ms: 2,
            updated_ms: 2,
        }
    }

    /// The TUI's review-card fixtures are what the queue writes - one per shape a review's
    /// outcome reaches a session or a hub in
    #[test]
    fn the_tuis_review_card_fixtures_are_what_the_queue_writes() {
        use crate::sessions::gatekeeper;
        // The review queue's session, as one daemon spells it. A fixture rather than a derived id
        // the id is per workspace now (`s-gatekeeper-<key>`), and a fixture that hashed a temp
        // path would embed a number no reader can check.
        let host = gatekeeper::session_for_fixture();
        let r = groupingsets();
        let as_message = |text: String| crate::harness::message_from_a_session(&host, &text, None);

        let blocked = ReviewRow {
            state: ReviewState::Blocked,
            attempts: 3,
            failure: "the reviewer `s-gatekeeper-sub-17920` vanished without a verdict".into(),
            ..r.clone()
        };
        let red_tip = ReviewRow {
            id: "red-main-60bf819c3342".into(),
            kind: ReviewKind::Target,
            branch: "main".into(),
            head_sha: "60bf819c33425f282d547ffa2df5e2d840a75bef".into(),
            reasons: vec![
                "The failure is a golden frame that differs, and both commits since the last \
                 green tip touch the palette"
                    .into(),
                "BUT neither commit's own gate run was kept, so which one broke it cannot be told \
                 from here"
                    .into(),
            ],
            ..r.clone()
        };
        let red_tip_blocked = ReviewRow {
            state: ReviewState::Blocked,
            failure: "a reviewer for `main` could not start: the VM did not boot: no KVM on this \
                      host"
                .into(),
            ..red_tip.clone()
        };
        let refused = ReviewRow {
            state: ReviewState::Rejected,
            reasons: vec![
                "The panic is gone, but the patch catches it rather than removing its cause: the \
                 executor still indexes past a zero-width key, and only the unwrap moved"
                    .into(),
                "The regression test asserts that nothing panics and nothing about the rows".into(),
            ],
            ..r.clone()
        };
        let handed = ReviewRow {
            state: ReviewState::Blocked,
            failure: "the review's worktree is gone: /home/dead/Projects/pgmem/.worktrees/\
                      panic-groupingsets-join does not exist."
                .into(),
            evidence: crate::mergequeue::HANDED_TO_PROJECT.into(),
            ..r.clone()
        };
        let child_gone = "`s-1789919514688401228-sub-1791743034603570463`: no session \
                          `s-1789919514688401228-sub-1791743034603570463` is live in this daemon";
        // Three reviewers whose VM did not start, as `attempt_failed` counts them.
        let placement_failures = [
            "the reviewer `s-gatekeeper-sub-17918` failed: placing this session in a firecode VM: \
             io: running firecode: No such file or directory",
            "the reviewer `s-gatekeeper-sub-17919` failed: placing this session in a firecode VM: \
             io: firecode up refused (exit status: 1): [firecode] starting a VM and leaving it up \
             (log: /home/dead/Projects/firecode/runs/up.Xq81aa.log)\n[firecode] the VM failed to \
             start:\n[firecode] error: the image rootfs.ext4 does not mount. Rebuild it.",
            "the reviewer `s-gatekeeper-sub-17920` failed: placing this session in a firecode VM: \
             io: running firecode: No such file or directory",
        ];
        let could_not_start_why = format!(
            "a reviewer for `{}` could not start: the VM did not boot: no KVM on this host",
            r.branch
        );
        let shapes: Vec<(&str, String)> = vec![
            ("review_cannot_decide_notice.txt", parked(&r)),
            ("review_blocked_notice.txt", parked(&blocked)),
            ("review_red_tip_cannot_decide_notice.txt", parked(&red_tip)),
            (
                "review_red_tip_blocked_notice.txt",
                parked(&red_tip_blocked),
            ),
            (
                "review_refused_message.txt",
                as_message(super::refused(&refused, &refused.reasons)),
            ),
            (
                "review_refused_root_message.txt",
                as_message(refused_to_root(
                    &refused,
                    &refused.reasons,
                    &refused.session_id,
                    child_gone,
                )),
            ),
            (
                "review_vetoed_message.txt",
                as_message(vetoed(
                    &r,
                    "the acceptance query has to return rows on the branch; land the COPY fix first",
                )),
            ),
            ("review_handed_over_notice.txt", handed_over(&handed)),
            (
                "review_needs_human_warning.txt",
                needs_human(
                    &r,
                    "reviewer:s-gatekeeper-sub-17917",
                    &crate::mergequeue::capacity::decisive_reason(&r.reasons),
                    &[
                        "2cefd4b97b287d1aaf6cafe6bfdc70af696575a2".to_string(),
                        "2ef5c95fa50f185772144660a54c769d695cfd06".to_string(),
                        r.head_sha.clone(),
                    ],
                ),
            ),
            (
                "review_needs_human_red_tip_warning.txt",
                needs_human(
                    &red_tip,
                    "reviewer:s-gatekeeper-sub-17930",
                    &crate::mergequeue::capacity::decisive_reason(&red_tip.reasons),
                    std::slice::from_ref(&red_tip.head_sha),
                ),
            ),
            (
                "review_blocked_after_warning.txt",
                blocked_after(
                    &r,
                    &attempts_spent(
                        3,
                        &r.head_sha,
                        &placement_failures
                            .iter()
                            .map(|w| crate::mergequeue::capacity::gist(w))
                            .collect::<Vec<_>>(),
                        true,
                    ),
                ),
            ),
            (
                "review_waiting_for_vm_warning.txt",
                waiting_for_vm(&r, "4 of 4 VM slots are busy"),
            ),
            (
                "review_vm_slots_exhausted_warning.txt",
                vm_slots_exhausted(
                    &r,
                    31,
                    "4 of 4 VM slots are busy",
                    &[
                        "sudo ip tuntap add dev fccode5 mode tap user $(id -u)".to_string(),
                        "sudo ip addr add 172.16.5.1/30 dev fccode5 && sudo ip link set fccode5 up"
                            .to_string(),
                    ],
                    &[],
                ),
            ),
            (
                "review_could_not_start_warning.txt",
                reviewer_could_not_start(&r, &could_not_start_why),
            ),
            (
                "review_cannot_run_warning.txt",
                review_cannot_run(
                    &r,
                    "the branch `agent/panic-groupingsets-join` is gone from the repository.",
                    false,
                ),
            ),
            (
                "review_refusal_undelivered_warning.txt",
                refusal_undelivered(&refused, child_gone),
            ),
        ];
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tui/src/app/tests/fixtures");
        for (name, text) in &shapes {
            let path = dir.join(name);
            if std::env::var_os("LETIBOT_BLESS_REVIEW_CARD").is_some() {
                std::fs::write(&path, text).unwrap();
            }
            let pinned = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert_eq!(
                text,
                &pinned,
                "the queue no longer writes what the TUI's review card parses ({})",
                path.display()
            );
        }
    }

    /// One firecode refusal on three rows, composed the daemon's way: the rows differ only in
    /// names the message lists anyway.
    fn handed_row(id: &str, branch: &str, head: &str, refusal: &str) -> ReviewRow {
        let head_sha = format!("{head}0000000000000000000000000000000000");
        let gists = vec![format!(
            "the reviewer's VM did not start - firecode: {refusal}"
        )];
        ReviewRow {
            id: id.into(),
            repository: "/the/repository".into(),
            target: "main".into(),
            kind: ReviewKind::Branch,
            session_id: "s-parent".into(),
            branch: branch.into(),
            worktree: Some(format!("/w/worktrees/{branch}")),
            base_sha: "4be1c07d9a2e5f3b8c6d1e0f7a9b2c4d6e8f0a1b".into(),
            head_sha: head_sha.clone(),
            brief: "the ask".into(),
            priority: letibot_tokencore::store::MergePriority::Subagent,
            fixes: None,
            state: ReviewState::Blocked,
            owner: String::new(),
            reviewer: None,
            deadline_ms: None,
            attempts: 3,
            failure: attempts_spent(3, &head_sha, &gists, true),
            verdict: None,
            verdict_by: None,
            reviewed_sha: None,
            reviewed_base: None,
            reasons: vec![],
            files: vec![],
            commands: vec![],
            evidence: format!(
                "{}: the review could not run",
                crate::mergequeue::HANDED_TO_PROJECT
            ),
            created_ms: 1,
            state_ms: 2,
            updated_ms: 2,
        }
    }

    const REFUSAL: &str = "io: refusing to copy /home/dead/Projects/letibot: it weighs 72.8 GiB \
                           after excluding [target, .claude/worktrees, node_modules, \
                           .git/worktrees], and the ceiling is 8.0 GiB";

    fn three_of_one_cause() -> Vec<ReviewRow> {
        vec![
            handed_row("m-a", "agent/a", "aaaaaaa", REFUSAL),
            handed_row("m-b", "agent/b", "bbbbbbb", REFUSAL),
            handed_row("m-c", "agent/c", "ccccccc", REFUSAL),
        ]
    }

    #[test]
    fn three_entries_of_one_cause_are_one_message_that_names_all_three() {
        let rows = three_of_one_cause();
        let owed: Vec<(Trouble, &ReviewRow)> = rows.iter().map(|r| (trouble_of(r), r)).collect();

        let messages = one_per_cause(&owed);
        assert_eq!(messages.len(), 1, "one cause is one message: {messages:#?}");
        let said = &messages[0];
        for (id, branch) in [("m-a", "agent/a"), ("m-b", "agent/b"), ("m-c", "agent/c")] {
            assert!(
                said.contains(&format!("`/queue approve {id}`")),
                "`{id}` is named with its verb: {said}"
            );
            assert!(
                said.contains(&format!("`{branch}`"))
                    && said.contains(&format!("/w/worktrees/{branch}")),
                "and its branch and worktree: {said}"
            );
        }
        assert_eq!(
            said.matches("it weighs 72.8 GiB").count(),
            1,
            "the shared reason is stated once: {said}"
        );
        assert!(
            said.contains("3 branches") && said.contains("The 3 entries"),
            "{said}"
        );
        assert!(
            said.contains("merge_via_session") && said.contains("Exception to the queue rule"),
            "the handover's instruction, not a refusal's: {said}"
        );
        assert!(
            said.contains("in the queue's overlay and in `queue status`"),
            "{said}"
        );
    }

    #[test]
    fn two_causes_are_two_messages_and_a_lone_entry_keeps_its_paragraph() {
        let mut rows = three_of_one_cause();
        rows.push(handed_row(
            "m-d",
            "agent/d",
            "ddddddd",
            "the gate is red: `cargo test` failed",
        ));
        let owed: Vec<(Trouble, &ReviewRow)> = rows.iter().map(|r| (trouble_of(r), r)).collect();

        let messages = one_per_cause(&owed);
        assert_eq!(messages.len(), 2, "{messages:#?}");
        assert!(messages[0].contains("3 branches"), "{}", messages[0]);
        assert_eq!(messages[1], handed_over(&rows[3]));
    }

    #[test]
    fn a_lone_entry_keeps_its_full_sentence() {
        let mut handed = three_of_one_cause();
        let one = handed.pop().expect("the fixture has rows");
        assert_eq!(
            one_per_cause(&[(Trouble::HandedOver, &one)]),
            vec![handed_over(&one)]
        );

        let blocked = ReviewRow {
            state: ReviewState::Blocked,
            evidence: "the review's worktree is gone".into(),
            failure: "the review's worktree is gone: /w/x does not exist".into(),
            ..groupingsets()
        };
        let cannot = groupingsets();
        let red = ReviewRow {
            kind: ReviewKind::Target,
            state: ReviewState::Blocked,
            branch: "main".into(),
            worktree: None,
            ..groupingsets()
        };
        for r in [&blocked, &cannot, &red] {
            let said = one_per_cause(&[(trouble_of(r), r)]);
            assert_eq!(said, vec![parked(r)]);
        }
    }

    #[test]
    fn the_two_kinds_never_fold_together() {
        let handed = three_of_one_cause().remove(0);
        let blocked = ReviewRow {
            evidence: "the review could not run".into(),
            ..handed.clone()
        };
        assert_eq!(trouble_of(&handed), Trouble::HandedOver);
        assert_eq!(trouble_of(&blocked), Trouble::BranchBlocked);

        let said = one_per_cause(&[
            (Trouble::HandedOver, &handed),
            (Trouble::BranchBlocked, &blocked),
        ]);
        assert_eq!(said.len(), 2, "{said:#?}");
        assert!(
            said[0].contains("Exception to the queue rule"),
            "{}",
            said[0]
        );
        assert!(said[1].contains("BLOCKED"), "{}", said[1]);
    }

    #[test]
    fn red_tips_of_two_repositories_never_fold_together() {
        let red = |id: &str, repo: &str| ReviewRow {
            id: id.into(),
            repository: repo.into(),
            kind: ReviewKind::Target,
            state: ReviewState::Blocked,
            branch: "main".into(),
            worktree: None,
            failure: "the gate's VM did not start".into(),
            ..groupingsets()
        };
        let rows = [
            red("t-a", "/r/one"),
            red("t-b", "/r/two"),
            red("t-c", "/r/one"),
        ];
        let owed: Vec<(Trouble, &ReviewRow)> = rows.iter().map(|r| (trouble_of(r), r)).collect();
        let folded = fold(&owed);
        assert_eq!(folded.len(), 2);
        assert_eq!(folded[0].first.id, "t-a");
        assert!(folded[0].text.contains("2 red tips"), "{}", folded[0].text);
        assert_eq!(folded[1].text, parked(&rows[1]));
    }

    #[test]
    fn a_cause_that_grew_says_only_its_new_entries() {
        let new = handed_row("m-d", "agent/d", "ddddddd", REFUSAL);
        let said = one_per_cause(&[(trouble_of(&new), &new)]);
        assert_eq!(said, vec![handed_over(&new)]);
        for told in ["m-a", "m-b", "m-c", "agent/a", "agent/b", "agent/c"] {
            assert!(!said[0].contains(told), "`{told}`: {}", said[0]);
        }
    }
}
