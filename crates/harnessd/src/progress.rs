//! A progress detector, because a round counter measures effort and not progress.
//!
//! A count of rounds is an open-loop guard (`docs/closed-loop.md`): it never looks at the effect,
//! so a model working hard and a model that is stuck are indistinguishable to it.
//!
//! The signals are facts the harness already computes: a repeated `(tool, arguments)` pair
//! ([`letibot_turn::events::args_digest`]), a result byte-identical to one already seen this turn
//! ([`letibot_tools::payload_digest`]), and a run of attempts that were not effects
//! ([`letibot_tools::builtins::intent::ledger::is_effect`], the ledger's own predicate, so two
//! instruments cannot disagree about one turn).
//!
//! A round made progress when at least one of its calls returned `Ok` with a result this turn had
//! not already seen. Payload novelty, not argument novelty: editing a file and reading it back is a
//! byte-identical call with a different answer, and that is progress. The repeated call is kept as
//! evidence for the stop.
//!
//! The stop is two-stage: at `stall_rounds - 1` stalled rounds the model is told what the harness
//! sees, once, and only a further stalled round stops the turn. Cutting a working turn costs more
//! than one extra round of a stuck one. The stop names what it saw with the denominator ("the last
//! 5 rounds ran 7 calls and 0 of 7 returned a result this turn had not already seen"), never a
//! round count, so an operator can contradict it.
//!
//! The breaker: a repeated call's NEW bytes are progress only when something else productive
//! happened since that call's last time, or when the call itself went from failing to landing.
//! Asked again with nothing in between, a call that landed the last time is not progress however
//! its bytes moved - a status table carries a clock, and a note re-read beside one read as
//! progress for 196 rounds. At [`REPEATS_BEFORE_THE_STEER`] such calls in a row the model is told
//! once, naming the call and the count; one more round of it ends the turn.

use std::collections::{HashMap, HashSet};

use letibot_tools::builtins::intent::ledger::is_effect;
use letibot_transcript::text::clip_chars_within;
use letibot_transcript::{ToolCall, ToolOutcome};

/// How many times in a row one call may be made, with no OTHER productive call between, before the
/// model is told it is repeating itself; the next round of it ends the turn. It rides on the
/// progress check being armed: `stall_rounds = 0` is the operator turning every check off.
pub const REPEATS_BEFORE_THE_STEER: usize = 3;

/// What one round of the tool loop did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Round {
    /// At least one call returned `Ok` with a result this turn had not seen.
    Progress,
    /// Nothing in the round returned a result that was not already in hand - or only a call
    /// repeating itself did, whatever bytes it brought back this time.
    /// One of these is normal. A run of them is the stop condition.
    Stalled,
    /// The round's calls returned results nothing can be judged by - a status query that timed
    /// out because the host never answered - so it is neither progress nor a stalled round. The
    /// run of stalled rounds is unchanged: a loaded remote host must not read as a stuck turn.
    Unmeasured,
}

/// One tool result, as the detector saw it. Kept only for the stalled window, so
/// the stop can name the evidence rather than the count.
#[derive(Debug, Clone)]
struct Observation {
    /// `args_digest(name\0arguments)` - what "the same call" means.
    key: String,
    /// `read path=src/main.rs` - the call, rendered for a human.
    label: String,
    /// `ok`, `abstained`, `failed`, … The tally the evidence prints.
    outcome: &'static str,
    /// This turn had already made this exact `(tool, arguments)` call.
    repeat_call: bool,
    /// Productive, as [`ProgressDetector::observe`] scores a result: it landed - `Ok` by the
    /// ledger's predicate, or a job it started - the bytes are new, and the call is not simply
    /// asking again. The round's verdict is read off this.
    productive: bool,
}

/// One call's book: its label, how many times this turn made it, whether its last time landed,
/// and how many productive results there were when it was last made.
#[derive(Debug)]
struct Call {
    label: String,
    count: usize,
    landed: bool,
    mark: usize,
}

/// The per-turn progress encoder. One per user turn: what counts as "already seen"
/// is scoped to the turn, because a file read in an earlier turn is a legitimate
/// thing to read again now.
#[derive(Debug)]
pub struct ProgressDetector {
    /// Consecutive stalled rounds that stop the turn. `0` disables the check and
    /// leaves only the round backstop - a declared state, not a silent default.
    stall_rounds: usize,
    /// `args_digest(name\0arguments)` → that call's book ([`Call`]).
    calls: HashMap<String, Call>,
    /// Every result payload digest this turn has seen.
    payloads: HashSet<String>,
    /// Results observed since the last [`ProgressDetector::end_round`].
    pending: Vec<Observation>,
    /// A result since the last round could not be judged: it came from a status query nobody
    /// answered. See [`Round::Unmeasured`].
    unmeasured: bool,
    /// How many results this turn were productive ([`ProgressDetector::observe`]): the mark a
    /// call's last time is compared with, which tells *asked again* from *asked after news*.
    productive: usize,
    /// The breaker's book: per call, how many times in a row it was made with no OTHER productive
    /// call between. Its own productivity does not break its run; any other's clears every run.
    runs: HashMap<String, usize>,
    /// Consecutive stalled rounds, ending at the last one observed.
    run: usize,
    /// The observations that make up the current stalled run. Cleared by progress.
    window: Vec<Observation>,
    /// The mid-run nudge is once per turn, for the same reason as the first: one is
    /// the error signal, two is the harness insisting.
    nudged: bool,
    /// The call with the longest such run as of the last round, and the run's length - kept only
    /// once it has reached [`REPEATS_BEFORE_THE_STEER`].
    repeat: Option<(String, usize)>,
    /// The breaker's steer is once per turn, for the same reason as the first.
    repeat_nudged: bool,
}

impl ProgressDetector {
    pub fn new(stall_rounds: usize) -> Self {
        Self {
            stall_rounds,
            calls: HashMap::new(),
            payloads: HashSet::new(),
            pending: Vec::new(),
            unmeasured: false,
            productive: 0,
            runs: HashMap::new(),
            run: 0,
            window: Vec::new(),
            nudged: false,
            repeat: None,
            repeat_nudged: false,
        }
    }

    /// Whether the check is on at all. `false` means the round backstop is the only
    /// thing that can stop a turn, which is the state this module exists to replace.
    pub fn armed(&self) -> bool {
        self.stall_rounds > 0
    }

    /// One tool result, as it came back. Call order, in call order.
    pub fn observe(&mut self, call: &ToolCall, outcome: &ToolOutcome, payload: &str) {
        // A status query about a remote job that timed out says nothing about the work - the host
        // did not answer - so it counts as neither progress nor a stalled round.
        if letibot_tools::builtins::jobs::status_went_unanswered(payload) {
            self.unmeasured = true;
            return;
        }
        let key =
            letibot_turn::events::args_digest(&format!("{}\u{0}{}", call.name, call.arguments));
        let entry = self.calls.entry(key.clone()).or_insert_with(|| Call {
            label: label(call),
            count: 0,
            landed: false,
            mark: 0,
        });
        let repeat_call = entry.count > 0;
        // In a row: made before, it landed then, and nothing productive has happened since.
        let in_a_row = repeat_call && entry.landed && entry.mark == self.productive;
        entry.count += 1;
        let label = entry.label.clone();

        let repeat_payload = !self.payloads.insert(letibot_tools::payload_digest(payload));
        let effect = is_effect(outcome);
        let backgrounded = matches!(outcome, ToolOutcome::Backgrounded { .. });
        // The rule, in one line: an `Ok` carrying bytes this turn has not seen - or a call that
        // STARTED A BACKGROUND JOB - and not the same call asked again with nothing in between,
        // whatever bytes it brought back this time (the module doc says why).
        let productive = (effect || backgrounded) && !repeat_payload && !in_a_row;
        if productive {
            self.productive += 1;
            self.runs.clear();
        }
        let run = self.runs.entry(key.clone()).or_insert(0);
        *run = if in_a_row { *run + 1 } else { 1 };
        entry.landed = effect || backgrounded;
        entry.mark = self.productive;

        self.pending.push(Observation {
            key,
            label,
            outcome: outcome_word(outcome),
            repeat_call,
            productive,
        });
    }

    /// Close the round and score it. Call once per round that ran tools.
    pub fn end_round(&mut self) -> Round {
        let pending = std::mem::take(&mut self.pending);
        // A round whose every result was a status query nobody answered is not scored either way:
        // the run of stalled rounds it would extend or clear is left exactly as it was.
        if pending.is_empty() && std::mem::take(&mut self.unmeasured) {
            return Round::Unmeasured;
        }
        self.unmeasured = false;
        // The rule, in one line: an `Ok` carrying bytes this turn has not seen - or a round that
        // STARTED A BACKGROUND JOB - as `observe` scored each result.
        let verdict = if pending.iter().any(|o| o.productive) {
            self.run = 0;
            self.window.clear();
            Round::Progress
        } else {
            self.run += 1;
            self.window.extend(pending);
            Round::Stalled
        };
        // And the breaker's longest run, kept only once it has reached the bar. A tie goes to the
        // smallest key, so one turn names one call and not two.
        let mut top: Vec<(&String, &usize)> = self
            .runs
            .iter()
            .filter(|(_, n)| **n >= REPEATS_BEFORE_THE_STEER)
            .collect();
        top.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        self.repeat = top
            .first()
            .map(|(k, n)| (self.calls[*k].label.clone(), **n));
        verdict
    }

    /// Consecutive stalled rounds ending at the last one scored.
    pub fn stalled_run(&self) -> usize {
        self.run
    }

    /// The turn should stop: `stall_rounds` rounds in a row produced nothing new.
    pub fn exhausted(&self) -> bool {
        self.armed() && self.run >= self.stall_rounds
    }

    /// The breaker's one correction, or `None`: the call being repeated and how many times in a
    /// row, told once per turn, on the first round its run reaches [`REPEATS_BEFORE_THE_STEER`].
    pub fn repeat_nudge(&mut self) -> Option<String> {
        if !self.armed() || self.repeat_nudged {
            return None;
        }
        let (label, n) = self.repeat.as_ref()?;
        self.repeat_nudged = true;
        Some(format!(
            "You ran `{label}` {n} times in a row and nothing else produced anything new. It will \
             answer the same again. Change the call, or end the turn and wait to be woken. One \
             more round of it ends the turn."
        ))
    }

    /// The breaker's stop: told once already, and the run one past [`REPEATS_BEFORE_THE_STEER`].
    pub fn repeats_exhausted(&self) -> bool {
        self.armed()
            && self.repeat_nudged
            && self
                .repeat
                .as_ref()
                .is_some_and(|(_, n)| *n > REPEATS_BEFORE_THE_STEER)
    }

    /// The breaker's stop, as a sentence naming what it saw.
    pub fn repeat_evidence(&self, rounds_run: usize, backstop: usize) -> String {
        let (label, times) = self.repeat.clone().unwrap_or_default();
        let backstop = match backstop {
            0 => "There is no round backstop - this is the repeat check".to_string(),
            rounds => {
                format!("The {rounds}-round backstop was not the reason - this is the repeat check")
            }
        };
        format!(
            "stopped after {rounds_run} round{}: `{label}` was run {times} times in a row and no \
             other call between produced anything this turn had not already seen, however its \
             bytes moved. {backstop}. If the turn was working, `--stall-rounds 0` turns the \
             progress check off altogether.",
            if rounds_run == 1 { "" } else { "s" }
        )
    }

    /// The one mid-run correction, or `None`. Fires one round before
    /// [`ProgressDetector::exhausted`] would, so a turn that is in fact working gets told what
    /// the harness sees and can say so, and a turn that is looping is stopped one round later.
    pub fn nudge(&mut self) -> Option<String> {
        if !self.armed() || self.nudged || self.run + 1 < self.stall_rounds || self.run == 0 {
            return None;
        }
        self.nudged = true;
        // two sentences - what the harness saw and what to do about it. The tally, the
        // repeat clause and the holding policy were ninety words read mid-turn, and a model
        // answers a wall of prose rather than the turn.
        Some(format!(
            "Your last {n} round{} returned nothing new. Answer if you can; otherwise try a \
             different query and say what you're looking for. One more empty round ends the turn.",
            if self.run == 1 { "" } else { "s" },
            n = self.run,
        ))
    }

    /// What the stalled window contained, with its denominator. `docs/tool-design-brief.md`
    /// The size of what was examined travels with the number.
    pub fn window_summary(&self) -> String {
        let calls = self.window.len();
        let mut tally: Vec<(&'static str, usize)> = Vec::new();
        for o in &self.window {
            match tally.iter_mut().find(|(w, _)| *w == o.outcome) {
                Some((_, n)) => *n += 1,
                None => tally.push((o.outcome, 1)),
            }
        }
        let tally = tally
            .iter()
            .map(|(w, n)| format!("{n} {w}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "the last {} round{} ran {calls} call{} and 0 of {calls} returned a result \
             this turn had not already seen ({tally})",
            self.run,
            if self.run == 1 { "" } else { "s" },
            if calls == 1 { "" } else { "s" },
        )
    }

    /// `` `read path=src/main.rs` ×3, `grep pattern=foo` ×2 ``, or `None` when no call in the
    /// window had been made before - a real and different state, and the one where the model
    /// was asking new questions that nothing could answer.
    pub fn repeats_clause(&self) -> Option<String> {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for o in self.window.iter().filter(|o| o.repeat_call) {
            if counts.iter().any(|(l, _)| *l == o.label) {
                continue;
            }
            let n = self.calls.get(&o.key).map(|c| c.count).unwrap_or(2);
            counts.push((o.label.clone(), n));
        }
        if counts.is_empty() {
            return None;
        }
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        counts.truncate(4);
        Some(format!(
            "already called this turn: {}",
            counts
                .iter()
                .map(|(l, n)| format!("`{l}` \u{d7}{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    /// The stop, as a sentence naming what it saw.
    pub fn evidence(&self, rounds_run: usize, backstop: usize) -> String {
        let mut s = format!(
            "stopped after {rounds_run} round{}: {}",
            if rounds_run == 1 { "" } else { "s" },
            self.window_summary()
        );
        if let Some(r) = self.repeats_clause() {
            s.push_str("; ");
            s.push_str(&r);
        }
        // `0` is the unbounded backstop, and "the 0-round backstop was not the
        // reason" would read as a bound of zero rather than as none.
        s.push_str(&match backstop {
            0 => ". There is no round backstop — this is the progress check, and it \
                  is the only thing that stopped the turn. If the turn was working, \
                  raise --stall-rounds."
                .to_string(),
            n => format!(
                ". The {n}-round backstop was not the reason — this is the progress \
                 check. If the turn was working, raise --stall-rounds."
            ),
        });
        s
    }
}

/// The outcome, as one word, for the tally. Deliberately not `Debug`: `NotRun { why: "…" }`
/// would put a whole sentence into a count, and this is the axis a reader scans.
fn outcome_word(outcome: &ToolOutcome) -> &'static str {
    match outcome {
        ToolOutcome::Ok => "ok",
        ToolOutcome::Abstained { .. } => "abstained",
        ToolOutcome::Failed { .. } => "failed",
        ToolOutcome::Denied { .. } => "denied",
        ToolOutcome::Timeout => "timed out",
        ToolOutcome::NotRun { .. } => "not run",
        ToolOutcome::Backgrounded { .. } => "backgrounded",
    }
}

/// `read path=src/main.rs` - the call as a person would name it. Every scalar argument, in
/// the order the model wrote them, rather than a guess at which one is the interesting one.
fn label(call: &ToolCall) -> String {
    let mut s = call.name.clone();
    if let Ok(serde_json::Value::Object(map)) =
        serde_json::from_str::<serde_json::Value>(&call.arguments)
    {
        let mut parts = Vec::new();
        for (k, v) in map.iter() {
            let rendered = match v {
                serde_json::Value::String(t) => t.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                // An array or an object would be the whole payload of a `write`.
                _ => continue,
            };
            parts.push(format!("{k}={}", clip(rendered.trim(), 40)));
        }
        if !parts.is_empty() {
            s.push(' ');
            s.push_str(&parts.join(" "));
        }
    }
    clip(&s, 90)
}

/// A label on one line, at most `max` characters: model-supplied text, so a byte slice would split
/// the first non-ASCII path anybody has.
fn clip(s: &str, max: usize) -> String {
    clip_chars_within(&s.replace(['\n', '\r'], " "), max)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: "c0".into(),
            name: name.into(),
            arguments: args.into(),
        }
    }

    fn ok() -> ToolOutcome {
        ToolOutcome::Ok
    }

    /// Starting a background job is progress, and the operator's own session is where it
    /// was measured
    #[test]
    fn starting_a_background_job_is_not_a_stalled_round() {
        let mut d = ProgressDetector::new(5);
        for i in 0..6 {
            d.observe(
                &call(
                    "bash",
                    &format!(r#"{{"command":"sleep {i}","background":true}}"#),
                ),
                &ToolOutcome::Backgrounded {
                    handle: format!("j{}", 100 + i),
                    ran_for_ms: 120,
                    how: letibot_transcript::Backgrounding::Asked,
                    next: "carry on".into(),
                },
                // the notice names the handle, which is what makes two of them differ
                &format!("as `j{}` — carry on", 100 + i),
            );
            assert!(
                matches!(d.end_round(), Round::Progress),
                "round {i} started a job and was scored stalled"
            );
        }
        assert_eq!(d.stalled_run(), 0);
        assert!(!d.exhausted());
    }

    /// The other half: backgrounding the SAME command twice in a row, with nothing else
    /// between, is quiet - the fix is not a licence to call every round progress.
    #[test]
    fn the_same_background_call_twice_is_still_quiet() {
        let mut d = ProgressDetector::new(5);
        for _ in 0..3 {
            d.observe(
                &call("bash", r#"{"command":"sleep 9","background":true}"#),
                &ToolOutcome::Backgrounded {
                    handle: "j7".into(),
                    ran_for_ms: 120,
                    how: letibot_transcript::Backgrounding::Asked,
                    next: "carry on".into(),
                },
                "as `j7` — carry on",
            );
            d.end_round();
        }
        // The FIRST one is still progress and the repeats are not - which is the rule
        // read correctly rather than a leniency: that round told the model `j7` exists, and
        // the two after it told it the same thing again.
        assert_eq!(d.stalled_run(), 2, "identical bytes are not progress");
    }

    /// A status query nobody answered is not a stalled round and not progress: it said nothing
    /// about the work, so a turn waiting on a loaded remote host is never cut for it.
    #[test]
    fn a_wait_whose_status_queries_all_timed_out_is_neither_progress_nor_a_stall() {
        let mut d = ProgressDetector::new(2);
        let silent = format!(
            "`build` is STILL RUNNING after 60s.\n\n  {}, so nothing here says the job is \
             stuck.\n\nIt was not killed.",
            letibot_tools::builtins::jobs::UNANSWERED_STATUS
        );
        for i in 0..6 {
            d.observe(
                &call("job_wait", r#"{"job":"j1"}"#),
                &ToolOutcome::Timeout,
                &silent,
            );
            assert_eq!(d.end_round(), Round::Unmeasured, "round {i}");
        }
        assert_eq!(d.stalled_run(), 0, "no stalled round was counted");
        assert!(!d.exhausted(), "a loaded host is not a stuck turn");

        // And the same outcome without the mark is a stalled round: a wait that timed out against a
        // host that answered is evidence, and a run of them is the stop.
        let mut plain = ProgressDetector::new(2);
        for _ in 0..2 {
            plain.observe(
                &call("job_wait", r#"{"job":"j1"}"#),
                &ToolOutcome::Timeout,
                "`build` is STILL RUNNING after 60s. It was not killed.",
            );
            assert_eq!(plain.end_round(), Round::Stalled);
        }
        assert!(plain.exhausted());
    }

    /// A round that was unmeasured in part is judged on its other results: the wait it held is not
    /// counted either way, and a real result beside it still decides the round.
    #[test]
    fn an_unmeasured_wait_beside_a_real_result_does_not_hide_it() {
        let mut d = ProgressDetector::new(2);
        d.observe(
            &call("job_wait", r#"{"job":"j1"}"#),
            &ToolOutcome::Timeout,
            &format!("  {}", letibot_tools::builtins::jobs::UNANSWERED_STATUS),
        );
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "new bytes");
        assert_eq!(d.end_round(), Round::Progress);
        assert_eq!(d.stalled_run(), 0);
    }

    #[test]
    fn new_work_every_round_never_stalls() {
        // The defect this module exists for: an investigation is long and every
        // round of it is legitimate. Twenty rounds of it must not be stopped.
        let mut d = ProgressDetector::new(5);
        for i in 0..20 {
            d.observe(
                &call("read", &format!(r#"{{"path":"f{i}"}}"#)),
                &ok(),
                &format!("body {i}"),
            );
            assert_eq!(d.end_round(), Round::Progress, "round {i}");
        }
        assert!(!d.exhausted());
        assert_eq!(d.stalled_run(), 0);
    }

    #[test]
    fn re_reading_an_unchanged_file_stops_the_turn_and_names_the_file() {
        // The first read is progress: those bytes were new. The three after it are
        // not, which is exactly the run the detector is counting.
        let mut d = ProgressDetector::new(3);
        for _ in 0..4 {
            d.observe(
                &call("read", r#"{"path":"src/main.rs"}"#),
                &ok(),
                "the same body",
            );
            d.end_round();
        }
        assert!(d.exhausted());
        let e = d.evidence(9, 200);
        assert!(e.contains("0 of 3"), "the denominator must travel: {e}");
        assert!(
            e.contains("read path=src/main.rs"),
            "the stop must name the call: {e}"
        );
        assert!(e.contains("\u{d7}4"), "and how many times it was made: {e}");
        assert!(
            !e.contains("without answering"),
            "never blame the model for working: {e}"
        );
    }

    #[test]
    fn a_read_after_an_edit_is_progress_even_though_the_call_repeats() {
        // The false positive that would matter most, and the reason the stop is on
        // payload novelty rather than on the repeated call.
        let mut d = ProgressDetector::new(2);
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "before");
        assert_eq!(d.end_round(), Round::Progress);
        d.observe(&call("edit", r#"{"path":"a"}"#), &ok(), "edited 1 line");
        assert_eq!(d.end_round(), Round::Progress);
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "after");
        assert_eq!(
            d.end_round(),
            Round::Progress,
            "the same call returned different bytes, which is the whole point"
        );
        assert!(!d.exhausted());
    }

    #[test]
    fn a_retry_after_a_transient_failure_is_progress() {
        let mut d = ProgressDetector::new(3);
        d.observe(
            &call("bash", r#"{"command":"curl x"}"#),
            &ToolOutcome::Failed {
                reason: "connection reset".into(),
            },
            "connection reset",
        );
        assert_eq!(d.end_round(), Round::Stalled);
        d.observe(&call("bash", r#"{"command":"curl x"}"#), &ok(), "200 OK");
        assert_eq!(d.end_round(), Round::Progress);
        assert_eq!(d.stalled_run(), 0, "one success clears the run");
    }

    #[test]
    fn a_run_of_abstentions_stalls_and_says_the_queries_were_new() {
        let mut d = ProgressDetector::new(3);
        for i in 0..3 {
            d.observe(
                &call("grep", &format!(r#"{{"pattern":"p{i}"}}"#)),
                &ToolOutcome::Abstained {
                    reason: "no match".into(),
                },
                &format!("0 of 20431 lines, pattern p{i}"),
            );
            d.end_round();
        }
        assert!(d.exhausted());
        assert!(d.repeats_clause().is_none(), "no call was repeated here");
        let e = d.evidence(3, 200);
        assert!(e.contains("3 abstained"), "the tally is the evidence: {e}");
    }

    #[test]
    fn the_nudge_fires_one_round_before_the_stop_and_only_once() {
        let mut d = ProgressDetector::new(3);
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "same");
        assert_eq!(d.end_round(), Round::Progress, "the first read was new");
        assert!(d.nudge().is_none());
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "same");
        d.end_round();
        assert!(d.nudge().is_none(), "one stalled round is normal");
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "same");
        d.end_round();
        let n = d.nudge().expect("the round before the stop");
        // two sentences. The call's name and the repeat tally went with the rest of the
        // policy, which is what a model mid-turn has no use for.
        assert!(!n.contains("read path=a"), "{n}");
        assert!(!d.exhausted(), "the nudge is a correction, not the stop");
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "same");
        d.end_round();
        assert!(
            d.nudge().is_none(),
            "one is the error signal, two is the harness insisting"
        );
        assert!(d.exhausted());
    }

    /// The nudge is read at the moment a turn is going wrong, so it says what to do and stops:
    /// the facts it must carry, and a budget no wall of prose can pass.
    #[test]
    fn the_nudge_says_what_to_do_and_no_more() {
        let mut d = ProgressDetector::new(3);
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "same");
        d.end_round();
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "same");
        d.end_round();
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "same");
        d.end_round();
        let n = d.nudge().expect("the round before the stop");
        assert_eq!(
            n,
            "Your last 2 rounds returned nothing new. Answer if you can; otherwise try a \
             different query and say what you're looking for. One more empty round ends the turn."
        );
        let lower = n.to_lowercase();
        for fact in ["answer if you can", "different query", "ends the turn"] {
            assert!(lower.contains(fact), "the nudge must say `{fact}`: {n}");
        }
        let words = n.split_whitespace().count();
        assert!(words <= 40, "the nudge is {words} words long: {n}");
        assert!(
            !n.contains("widen the search") && !n.contains("not how many you make"),
            "the policy aside is not the model's to act on: {n}"
        );
    }

    #[test]
    fn zero_disarms_and_says_so() {
        let mut d = ProgressDetector::new(0);
        assert!(!d.armed());
        for _ in 0..50 {
            d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "same");
            d.end_round();
        }
        assert!(!d.exhausted(), "off is off; the backstop is the only stop");
        assert!(d.nudge().is_none());
    }

    #[test]
    fn a_mixed_round_with_one_new_result_is_progress() {
        // Three repeats and one novel call in the same round: the turn is working.
        let mut d = ProgressDetector::new(2);
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "a");
        d.end_round();
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "a");
        d.observe(&call("read", r#"{"path":"b"}"#), &ok(), "b");
        assert_eq!(d.end_round(), Round::Progress);
    }

    #[test]
    fn labels_survive_non_ascii_and_do_not_carry_a_payload() {
        let l = label(&call("write", r#"{"path":"файл.rs","content":"…"}"#));
        assert!(l.contains("path=файл.rs"), "{l}");
        let long = "x".repeat(500);
        let l = label(&call("bash", &format!(r#"{{"command":"{long}"}}"#)));
        assert!(
            l.chars().count() <= 90,
            "the label is bounded: {}",
            l.chars().count()
        );
    }

    #[test]
    fn two_identical_calls_in_one_round_are_a_repeat() {
        let mut d = ProgressDetector::new(1);
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "a");
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "a");
        assert_eq!(
            d.end_round(),
            Round::Progress,
            "the first of the two was new, so the round did produce something"
        );
        d.observe(&call("read", r#"{"path":"a"}"#), &ok(), "a");
        assert_eq!(d.end_round(), Round::Stalled);
        assert_eq!(
            d.repeats_clause().as_deref(),
            Some("already called this turn: `read path=a` ×3"),
            "the count is calls this turn, and it is worded that way"
        );
    }

    /// THE ONE THIS IS FOR: the same call asked again and again, with nothing else productive
    /// between, is not progress however its bytes move - a status table carries a clock. The model
    /// is told once, naming the call and the count, and the next round of it ends the turn.
    #[test]
    fn the_same_call_in_a_row_is_told_once_and_then_ends_the_turn() {
        let mut d = ProgressDetector::new(5);
        d.observe(&call("ps", "{}"), &ok(), "up 4m01s");
        assert_eq!(d.end_round(), Round::Progress, "the first read was new");
        for n in 2..=3 {
            d.observe(&call("ps", "{}"), &ok(), &format!("up 4m0{n}s"));
            assert_eq!(
                d.end_round(),
                Round::Stalled,
                "round {n}: the same call, a clock in its bytes"
            );
        }
        let nudge = d.repeat_nudge().expect("told once, at the third in a row");
        assert!(nudge.contains("`ps` 3 times in a row"), "{nudge}");
        assert!(
            !d.repeats_exhausted(),
            "the nudge is a correction, not the stop"
        );
        d.observe(&call("ps", "{}"), &ok(), "up 4m04s");
        assert_eq!(d.end_round(), Round::Stalled);
        assert!(
            d.repeat_nudge().is_none(),
            "one is the error signal, two is the harness insisting"
        );
        assert!(d.repeats_exhausted(), "told once, and one more round of it");
        assert!(
            !d.exhausted(),
            "three stalled rounds of five: the breaker is what stopped it"
        );
        let e = d.repeat_evidence(4, 200);
        assert!(e.contains("`ps` was run 4 times in a row"), "{e}");
    }

    /// The same call one under the bar, then a different and productive call: a turn that is
    /// working. Nothing is said, and the productive call starts the count again.
    #[test]
    fn a_repeat_broken_by_a_productive_call_is_not_a_stall() {
        let mut d = ProgressDetector::new(5);
        for n in 1..=2 {
            d.observe(
                &call("read", r#"{"path":"notes.md"}"#),
                &ok(),
                &format!("line {n}"),
            );
            d.end_round();
        }
        assert!(d.repeat_nudge().is_none(), "two in a row is under the bar");
        d.observe(
            &call("grep", r#"{"pattern":"fn main"}"#),
            &ok(),
            "src/main.rs:12",
        );
        assert_eq!(
            d.end_round(),
            Round::Progress,
            "a different call, new bytes"
        );
        assert!(d.repeat_nudge().is_none());
        assert!(!d.repeats_exhausted());
        // And the note again: something productive happened since its last time, so its new bytes
        // are news and the count starts over.
        d.observe(&call("read", r#"{"path":"notes.md"}"#), &ok(), "line 3");
        assert_eq!(d.end_round(), Round::Progress);
        assert!(d.repeat_nudge().is_none());
        assert!(!d.repeats_exhausted());
    }

    /// A poll that alternates between two reads, each bringing bytes the turn had not seen, is not
    /// a stall: every read has the OTHER read's news between it and its last time. That is how it
    /// is told from the loop above - not by how many times a call was made, but by whether anything
    /// else productive happened since the time before.
    #[test]
    fn two_reads_alternating_with_fresh_bytes_are_a_poll_and_not_a_stall() {
        let mut d = ProgressDetector::new(5);
        for n in 0..8 {
            d.observe(
                &call("read", r#"{"path":"build.log"}"#),
                &ok(),
                &format!("compiled {n}"),
            );
            d.observe(
                &call("read", r#"{"path":"status.json"}"#),
                &ok(),
                &format!("{{\"done\":{n}}}"),
            );
            assert_eq!(d.end_round(), Round::Progress, "round {n}");
            assert!(d.repeat_nudge().is_none(), "round {n}");
        }
        assert!(!d.repeats_exhausted());
        assert!(!d.exhausted());
        assert_eq!(d.stalled_run(), 0);
    }

    /// The operator's preload child: a note re-read for the same bytes, beside a status table whose
    /// only change is its clock. The table's fresh bytes made every round progress - 196 of them.
    /// Now the round is stalled from the second, and the run is the table's.
    #[test]
    fn a_note_re_read_beside_a_status_clock_is_a_stall_from_the_second_round() {
        let mut d = ProgressDetector::new(5);
        for n in 0..4 {
            d.observe(&call("read", r#"{"path":"NOTE.md"}"#), &ok(), "the note");
            d.observe(&call("ps", "{}"), &ok(), &format!("up 4m0{n}s"));
            let want = if n == 0 {
                Round::Progress
            } else {
                Round::Stalled
            };
            assert_eq!(d.end_round(), want, "round {n}");
            d.repeat_nudge();
        }
        assert!(
            d.repeats_exhausted(),
            "told at the third round, stopped at the fourth"
        );
        let e = d.repeat_evidence(4, 0);
        assert!(e.contains("`ps` was run 4 times in a row"), "{e}");
    }

    /// `0` is the progress check off, and the breaker with it: the round backstop is then the
    /// only stop, which is the state the operator asked for.
    #[test]
    fn zero_disarms_the_breaker_too() {
        let mut d = ProgressDetector::new(0);
        for n in 0..50 {
            d.observe(&call("ps", "{}"), &ok(), &format!("up 4m{n:02}s"));
            d.end_round();
            assert!(d.repeat_nudge().is_none());
        }
        assert!(!d.repeats_exhausted());
    }
}
