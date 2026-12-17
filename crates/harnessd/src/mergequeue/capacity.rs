//! A reviewer that could not be PLACED for want of a free VM slot is not an attempt - and
//! the words a review that stops for a person says about why. [`review_limit`] is the claim limit
//! for a placement.

use letibot_tokencore::store::QueueTransition;
use letibot_transcript::text::clip_chars;

use super::settings::Reviewers;

/// Cores one reviewer is budgeted on a machine it shares.
pub const CORES_PER_REVIEWER: f64 = 4.0;

/// The most reviewers one machine takes, whatever its cores.
pub const PER_HOST_MAX: usize = 4;

/// How many reviewers one machine can take now: `spare / CORES_PER_REVIEWER`, floored and capped
/// at [`PER_HOST_MAX`]. `0` means not this pass, not never.
pub fn reviewers_fit(spare: f64) -> usize {
    // NaN as well as zero and below: a machine whose spare cores were not measured takes nobody.
    if spare.is_nan() || spare <= 0.0 {
        return 0;
    }
    ((spare / CORES_PER_REVIEWER).floor() as usize).min(PER_HOST_MAX)
}

/// How many reviews a queue claims at once for its placement. `vm` keeps
/// [`crate::mergequeue::serve::MAX_REVIEWING`]. `host` takes `at_once`, else `host_capacity`.
/// At least one: a limit of zero reads on screen like a broken queue.
pub fn review_limit(placement: Reviewers, at_once: Option<usize>, host_capacity: usize) -> usize {
    match placement {
        Reviewers::Vm => crate::mergequeue::serve::MAX_REVIEWING,
        Reviewers::Host => at_once.unwrap_or(host_capacity).max(1),
    }
}

/// The clause a review waiting for a VM slot leads its move (and `failure`) with - what the
/// claim reads to hold the row until its not-before time, and what [`streak`] counts.
pub const WAITING_FOR_SLOT: &str = "waiting for a free VM slot";

/// The clause for a pool of machines with no room. Its own sentence so the VM register never says
/// it about a machine that simply has its reviewers on it.
pub const WAITING_FOR_ROOM: &str = "waiting for a free reviewer slot";

/// How long a row waits for a reviewer slot before it is claimed again. Short: a host slot frees
/// when a reviewer finishes, and a longer hold would leave a free machine idle.
pub const ROOM_RETRY_MS: u64 = 15 * 1000;

/// The clause added to the move on which a long wait was raised - so it is raised once.
pub const SLOTS_EXHAUSTED: &str = "VM slots exhausted";

/// A wait this long is raised (once): slots are not freeing on their own.
pub const LONG_WAIT_MS: u64 = 30 * 60 * 1000;

/// firecode's capacity refusal, read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmCapacity {
    /// The tap the run needed (`fccode5`).
    pub tap: Option<String>,
    /// Taps that exist - firecode's slots.
    pub slots: Option<u32>,
    /// Taps with carrier - slots in use.
    pub busy: Option<u32>,
    /// firecode's own lines for raising the ceiling, verbatim (`sudo ip tuntap add …`).
    pub raise_ceiling: Vec<String>,
}

impl VmCapacity {
    /// "4 of 4 VM slots are busy", or as much of it as firecode said.
    pub fn busy_line(&self) -> String {
        match (self.busy, self.slots) {
            (Some(b), Some(s)) => format!("{b} of {s} VM slots are busy"),
            (None, Some(s)) => format!("all {s} VM slots are busy"),
            _ => "every VM slot is busy".to_string(),
        }
    }
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Is this placement failure firecode saying it has no free slot? `None` otherwise.
/// Read from facts firecode states (a tap it could not make, or taps with carrier), not its banner, so a wrapper dropping the `[firecode]` prefixes is the same shortage.
pub fn vm_capacity(why: &str) -> Option<VmCapacity> {
    let flat = collapse(why);
    let wants_a_tap = flat.contains("needs tap");
    let counted = flat.contains("tap(s) exist") && flat.contains("have carrier");
    let taken = flat.contains("slots below this one were taken");
    let needs_root = flat.contains("creating one needs root");
    if !(counted || taken || (wants_a_tap && needs_root)) {
        return None;
    }
    let number_before = |marker: &str| -> Option<u32> {
        let i = flat.find(marker)?;
        flat[..i].split_whitespace().last()?.parse().ok()
    };
    let tap = flat
        .split("needs tap ")
        .nth(1)
        .and_then(|rest| rest.split([',', ' ']).next())
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let raise_ceiling = why
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("sudo "))
        .map(str::to_string)
        .collect();
    let slots = number_before(" tap(s) exist");
    // No slot at all is not a shortage: a host on which no tap was ever made never frees one
    // by waiting, so that refusal stays a placement failure a person has to see.
    if slots == Some(0) {
        return None;
    }
    Some(VmCapacity {
        tap,
        slots,
        busy: number_before(" have carrier"),
        raise_ceiling,
    })
}

/// How long a review waits for a slot before it is tried again - the `nth` refusal in a row
/// 1 minute, 2, 5, and every 5 after.
pub fn retry_after_ms(nth: u32) -> u64 {
    const MIN: u64 = 60 * 1000;
    match nth {
        0 | 1 => MIN,
        2 => 2 * MIN,
        _ => 5 * MIN,
    }
}

/// The capacity wait a row is in, read off its history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Streak {
    /// Capacity refusals in a row, newest back to the last other outcome.
    pub refusals: u32,
    /// When the first of them was written.
    pub since_ms: Option<u64>,
    /// Whether one of them already raised the long wait.
    pub raised: bool,
}

/// Walk the row's moves newest first: capacity refusals count, the claims and starts between them
/// are passed over, and anything else (a verdict, a counted failure) ends the streak.
pub fn streak(history: &[QueueTransition]) -> Streak {
    let mut s = Streak::default();
    for t in history.iter().rev() {
        let from = t.from_state.as_deref().unwrap_or("");
        if t.to_state == "waiting" && t.why.starts_with(WAITING_FOR_SLOT) {
            s.refusals += 1;
            s.since_ms = Some(t.at_ms);
            s.raised |= t.why.contains(SLOTS_EXHAUSTED);
        } else if (t.to_state == "reviewing" && matches!(from, "waiting" | "reviewing"))
            || (t.to_state == "waiting" && from == "waiting")
        {
            // A claim, a reviewer started, or a note on a waiting row: none ends a wait.
            continue;
        } else {
            break;
        }
    }
    s
}

/// The capacity wait of a branch, across its rows - one wait while any row of the branch is in
/// one: `first` only when none was, `since_ms` the earliest refusal of any, and `raised` when any of
/// them already raised the long wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BranchWait {
    /// This refusal opens the wait: no row of the branch was in one.
    pub first: bool,
    /// When the branch's wait began.
    pub since_ms: Option<u64>,
    /// The long wait was already raised for it.
    pub raised: bool,
}

pub fn branch_wait(own: Streak, others: &[Streak]) -> BranchWait {
    let waiting: Vec<&Streak> = others.iter().filter(|s| s.refusals > 0).collect();
    BranchWait {
        first: own.refusals == 0 && waiting.is_empty(),
        since_ms: own
            .since_ms
            .into_iter()
            .chain(waiting.iter().filter_map(|s| s.since_ms))
            .min(),
        raised: own.raised || waiting.iter().any(|s| s.raised),
    }
}

/// Is a waiting row held back by a wait it did not spend an attempt on? - its `failure`
/// leads with one of the wait clauses ([`WAITING_FOR_SLOT`], [`WAITING_FOR_ROOM`],
/// [`crate::mergequeue::review::WAITING_FOR_TREE`] or either of
/// [`crate::mergequeue::model_limit`]'s two limit clauses) and its not-before time is still ahead.
pub fn held_until(failure: &str, deadline_ms: Option<u64>, now_ms: u64) -> bool {
    (failure.starts_with(WAITING_FOR_SLOT)
        || failure.starts_with(WAITING_FOR_ROOM)
        || failure.starts_with(super::review::WAITING_FOR_TREE)
        || super::model_limit::is_a_limit_clause(failure)
        || super::model_limit::is_quota_clause(failure))
        && deadline_ms.is_some_and(|d| d > now_ms)
}

/// The one line of a failure a person reads - firecode's own `error:` sentence when it is there
/// (its first line says "starting a VM and leaving it up", which says nothing), else the first.
pub fn gist(why: &str) -> String {
    let line = match why.find("[firecode] error:") {
        Some(i) => {
            let rest = collapse(&why[i + "[firecode] error:".len()..]);
            let end = rest.find(". ").map(|e| e + 1).unwrap_or(rest.len());
            let placing = why.contains("placing this session in a firecode VM");
            format!(
                "{}firecode: {}",
                if placing {
                    "the reviewer's VM did not start — "
                } else {
                    ""
                },
                &rest[..end]
            )
        }
        None => why.lines().next().unwrap_or("").trim().to_string(),
    };
    clip_chars(&line, 240)
}

/// The sentence a reviewer's `needs_human` turned on - a sentence opening `BUT`/`But`, else one
/// with a `BUT` in it, else one with ` but `, else the first. Chosen, never paraphrased.
pub fn decisive_reason(reasons: &[String]) -> String {
    let sentences: Vec<String> = reasons.iter().flat_map(|r| sentences(r)).collect();
    let pick = sentences
        .iter()
        .find(|s| s.starts_with("BUT ") || s.starts_with("But "))
        .or_else(|| sentences.iter().find(|s| s.contains(" BUT ")))
        .or_else(|| sentences.iter().find(|s| s.contains(" but ")))
        .or_else(|| sentences.first());
    clip_chars(pick.map(String::as_str).unwrap_or(""), 400)
}

/// Sentences of one reason: split after `.`, `!` or `?` followed by a space and a capital (or a
/// backtick) - so `mod.rs:670` and `i.e. pristine` are not cut.
fn sentences(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < chars.len() {
        cur.push(chars[i]);
        let end = matches!(chars[i], '.' | '!' | '?')
            && chars.get(i + 1) == Some(&' ')
            && chars
                .get(i + 2)
                .is_some_and(|c| c.is_uppercase() || *c == '`');
        if end {
            let s = cur.trim().to_string();
            if !s.is_empty() {
                out.push(s);
            }
            cur.clear();
        }
        i += 1;
    }
    let s = cur.trim().to_string();
    if !s.is_empty() {
        out.push(s);
    }
    out
}

/// The heads reviewers could not decide at, oldest first, read off the row's history (the
/// verdict's move says "… could not decide at SHA: …").
pub fn undecided_heads(history: &[QueueTransition]) -> Vec<String> {
    history
        .iter()
        .filter(|t| t.to_state == "cannot_decide")
        .filter_map(|t| {
            let rest = t.why.split(" could not decide at ").nth(1)?;
            let sha = rest.split([':', ' ']).next()?.trim();
            (!sha.is_empty()).then(|| sha.to_string())
        })
        .collect()
}

/// The short form of a head a sentence carries.
pub fn short(sha: &str) -> String {
    sha.chars().take(7).collect()
}

#[cfg(test)]
pub(crate) mod tests;
