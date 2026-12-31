//! The scrub, as a projection. Anything interactive is stripped from the stored copy, or it
//! is acted on twice. [`is_interactive`] is the only place the rule lives; what was stripped
//! travels in [`ScrubReport`].

use std::collections::{HashMap, HashSet};

use crate::event::{DecisionOutcome, Envelope, SessionEvent};

/// Which artifact of the stream is being produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projection {
    /// Fan-out to an attached head, as it happens. Nothing is stripped: an open
    /// question *should* reach the head that is there to answer it.
    Live,
    /// Anything replayed - a late head's snapshot, a resume gap, a stored session.
    /// Interactive frames are stripped.
    Stored,
}

/// Is replaying this event capable of causing a second action, or of showing a state that has
/// since moved? `DecisionRequested` answers yes and is then *rescued* by [`StoredProjection`] when
/// it is still unsettled: settledness is a property of the rest of the stream, not of one event.
pub fn is_interactive(event: &SessionEvent) -> bool {
    match event {
        // Ephemeral: a progress frame from four minutes ago is a lie about now.
        SessionEvent::PromptProgress { .. } => true,
        // Ephemeral, the same way: the counter's durable residue is
        // `TurnFinished`'s `usage.predicted_tokens`, and a count from a turn that
        // has ended is a state that is no longer true.
        SessionEvent::TokensGenerated { .. } => true,
        // Ephemeral, and worse: partial tool output replayed reads as new output.
        SessionEvent::ToolProgress { .. } => true,
        // An open question. Settled ones are dropped, open ones are rescued.
        SessionEvent::DecisionRequested { .. } => true,
        // A password prompt is answered on the connection that raised it, within
        // its deadline; replayed, it would show a masked field for a sudo that
        // has long since failed. Its settlement is a record and stays.
        SessionEvent::SecretRequested { .. } => true,
        // A card for the operator's own run, and the same rule as the password's. It names a
        // live `req_id` for a run that is blocked right now, so it is raised on the live fan-out;
        // every other head's way in is `!send`. Its settlement is a record and stays.
        SessionEvent::PromptRequested { .. } => true,
        // Replayed, this would ask a head to draw itself for a tool call that
        // finished long ago.
        SessionEvent::ScreenRequested { .. } => true,
        // Ephemeral, like a progress frame: a job-output window is what the job had written when
        // the head asked. The job's durable residue is `JobSettled`.
        SessionEvent::JobOutput { .. } => true,
        // Ephemeral for `JobOutput`'s reason: a seat job's window is what its log held when the
        // head asked, and the seat's own `seat_job` row is the durable residue.
        SessionEvent::SeatJobOutput { .. } => true,
        // Ephemeral: a fill's *progress* walks while it fills. The durable residue is the rows it
        // appended and the note that says it finished.
        SessionEvent::Filling { .. } => true,
        // Ephemeral for `Filling`'s reason: what survives a compaction is the fork and the
        // `compacted` warning.
        SessionEvent::CompactionProgress { .. } => true,
        // Ephemeral, for `Filling`'s reason: a held count is true NOW, and the delivery that ends
        // the hold is a durable row of its own.
        SessionEvent::HeldResults { .. } => true,
        // Ephemeral, and what replaces it is the hub's own republish: what a session is
        // waiting on is true NOW, and the hub says the current one to every head that attaches or
        // resyncs (`Inner::activity_now`), exactly as it does the held counts.
        SessionEvent::ActivityChanged { .. } => true,
        // Ephemeral, and the republish is the whole point of the event: a series of retries is
        // one row whose value moves, and a replay would draw every value it had. The hub says the
        // current one to every head that attaches or resyncs (`Inner::retry_now`).
        SessionEvent::ModelRetry { .. } => true,
        // Ephemeral, and for the same reason: a wait for a first byte is true NOW, and replayed to
        // a head four minutes later it would draw a screen waiting on a door that has answered.
        SessionEvent::FirstByte { .. } => true,
        // Ephemeral, and it is the wait above's own clause: the door's queue depth is true NOW, and
        // replayed it would draw a request waiting behind others that were served minutes ago.
        SessionEvent::DoorQueue { .. } => true,
        // Ephemeral, and it is the same reason one turn on: a pane's view is the answer to a
        // look, and a look from four minutes ago describes four minutes ago. A head asks again
        // when the operator opens the pane.
        SessionEvent::PluginPane { .. } => true,
        // The same, and doubly: a gone-pane replayed to a head that never saw the pane is a
        // subtraction from nothing. The durable fact this leaves behind is that the layer's
        // panes are not drawn, which the daemon answers when it is asked.
        SessionEvent::PluginPaneGone { .. } => true,

        // Everything below is durable: replaying it states a fact that is still
        // true, or that was true at its seq and is timestamped as such.
        SessionEvent::TurnStarted { .. }
        | SessionEvent::Delta { .. }
        | SessionEvent::ToolCallProposed { .. }
        | SessionEvent::DecisionAnswered { .. }
        | SessionEvent::ToolStarted { .. }
        | SessionEvent::ToolFinished { .. }
        | SessionEvent::TurnFinished { .. }
        | SessionEvent::TurnEnded { .. }
        | SessionEvent::TurnInterrupted { .. }
        | SessionEvent::TurnFailed { .. }
        | SessionEvent::TranscriptAppended { .. }
        // Durable, and the *point* of it is that it is durable: it exists so the
        // stored projection of the stream contains the conversation. Stripping it
        // would put back the hole it was added to close.
        | SessionEvent::TranscriptContent { .. }
        // Durable for the same reason: it fills a row, and the row is.
        | SessionEvent::Citations { .. }
        // Durable, and it has to be. A reconnecting head replays the gap it missed rather
        // than taking a snapshot, and a fork it does not see replayed is the conversation drawn
        // twice - the defect this event exists to end.
        | SessionEvent::TranscriptForked { .. }
        | SessionEvent::HeadAttached { .. }
        | SessionEvent::HeadDetached { .. }
        | SessionEvent::Warning { .. }
        | SessionEvent::SecretSettled { .. }
        | SessionEvent::PromptSettled { .. }
        | SessionEvent::Explain { .. }
        // Durable: "bob interrupted at 14:02" stays true. It is a record of what a
        // head did, not a request for a head to do something.
        | SessionEvent::CommandIssued { .. }
        // Durable: the session still has that name. A head replaying it re-reads a
        // fact that is still true, which is exactly the test above.
        | SessionEvent::SessionRenamed { .. }
        // Durable: the list is what it is as of this seq, and a head replaying
        // the backlog keeps the last one it saw.
        | SessionEvent::TodosUpdated { .. }
        // Durable, and deliberately so. A denial is a decision taken on the operator's behalf
        // that only they can lift, and the grant path is still live for a late head. It is not a
        // `DecisionRequested`: nothing is waiting on an answer.
        | SessionEvent::DenialRaised { .. } => false,
        // Durable: "this session spawned a subagent and it is running/done/failed"
        // stays true, and a head replaying the backlog keeps the latest state for
        // each subagent, which is exactly what a tree is drawn from.
        | SessionEvent::Subagent { .. }
        // Durable: a background job settles between turns, when nobody else is publishing, and
        // scrubbing it would put every head's picture of the job back at "running" forever.
        | SessionEvent::JobSettled { .. } => false,
        // Durable: the admission is recorded whether or not the head that asked is still
        // watching. A replay that dropped it would show a `ToolResult` row with an `origin`
        // and no decision standing behind it.
        | SessionEvent::OperatorCallAllowed { .. }
        // Durable, like `ToolStarted`: what ends it is the run's own rows, right behind it in
        // the stream, and a head replaying a gap with the line's echo still pending would draw
        // it `queued` again until they arrived.
        | SessionEvent::OperatorShellStarted { .. }
        // Durable: a queue move is a fact about the queue that does not stop being true, and
        // the log is where a person reads WHY a row moved after the pane has moved on.
        | SessionEvent::QueueMoved { .. } => false,
        // Durable: what the provider did at 14:02 stays true, and it is the record an automation
        // replays to explain why a turn died after the daemon has moved on.
        | SessionEvent::ProviderTrouble { .. } => false,
    }
}

/// What the scrub removed, by reason. A head that suppresses events must be able
/// to say how many, and so must the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ScrubReport {
    /// Prefill progress frames dropped as stale.
    pub prompt_progress: u64,
    /// Generation counters dropped as stale.
    pub tokens_generated: u64,
    /// Partial tool output dropped so it is not acted on twice.
    pub tool_progress: u64,
    /// Decision prompts dropped because the decision had already settled. This is
    /// the count that, if it is ever nonzero on a *live* path, means a head is
    /// about to be asked something twice.
    pub settled_decisions: u64,
    /// Job-output windows dropped as stale. A window is what the job had written
    /// when a head asked, so a replayed one is a lie about now - the same shape as
    /// the progress frames above, and the pane re-reads rather than replaying.
    /// A seat's job window counts here too: one counter on the wire, not one per kind.
    #[serde(default)]
    pub job_output: u64,
}

impl ScrubReport {
    pub fn total(&self) -> u64 {
        self.prompt_progress
            + self.tokens_generated
            + self.tool_progress
            + self.settled_decisions
            + self.job_output
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

/// The stored projection of a window of the stream. Two passes, because settledness is lookahead:
/// the settled set comes from the whole log, so a decision answered before a resuming head's
/// `since_seq` is still not re-asked.
#[derive(Debug, Clone, Default)]
pub struct StoredProjection {
    settled: HashSet<String>,
    outcomes: HashMap<String, DecisionOutcome>,
    report: ScrubReport,
}

impl StoredProjection {
    /// Learn what has settled, from every event the daemon still remembers.
    pub fn of<'a>(all: impl Iterator<Item = &'a Envelope>) -> Self {
        let mut p = StoredProjection::default();
        for env in all {
            if let SessionEvent::DecisionAnswered {
                req_id, outcome, ..
            } = &env.event
            {
                p.settled.insert(req_id.clone());
                p.outcomes.insert(req_id.clone(), outcome.clone());
            }
        }
        p
    }

    /// Whether a decision has been answered. The snapshot's fold uses this to
    /// decide whether a request is *open* or *settled*.
    pub fn is_settled(&self, req_id: &str) -> bool {
        self.settled.contains(req_id)
    }

    pub fn outcome(&self, req_id: &str) -> Option<&DecisionOutcome> {
        self.outcomes.get(req_id)
    }

    /// Project one envelope. `None` means it was stripped, and the reason has been
    /// counted.
    pub fn keep(&mut self, env: &Envelope) -> Option<Envelope> {
        match &env.event {
            SessionEvent::PromptProgress { .. } => {
                self.report.prompt_progress += 1;
                None
            }
            SessionEvent::TokensGenerated { .. } => {
                self.report.tokens_generated += 1;
                None
            }
            SessionEvent::ToolProgress { .. } => {
                self.report.tool_progress += 1;
                None
            }
            SessionEvent::DecisionRequested { req_id, .. } if self.settled.contains(req_id) => {
                self.report.settled_decisions += 1;
                None
            }
            // A password prompt is answered on the connection that raised it, within its deadline:
            // replayed, it would draw a masked field for a program that has long since given up.
            // What is true NOW is the snapshot's `open_secrets`, which the hub fills from what it
            // is holding. Not counted: the report's fields are on the wire.
            SessionEvent::SecretRequested { .. } => None,
            // A job-output window is what the job had written when the head asked; replayed it
            // shows a state that has moved, so the pane that wants it asks again.
            SessionEvent::JobOutput { .. } => {
                self.report.job_output += 1;
                None
            }
            // A seat job's window, dropped for `JobOutput`'s reason: replayed, it would show the
            // seat's log at the byte it had when some other head asked. Counted with `job_output`,
            // which is one counter on the wire rather than one per kind.
            SessionEvent::SeatJobOutput { .. } => {
                self.report.job_output += 1;
                None
            }
            // The held counts are true NOW, and the hub says the current ones to every head that
            // attaches or resyncs (`Inner::held_now`). Not counted: the report's fields are on the wire.
            SessionEvent::HeldResults { .. } => None,
            // The activity is true NOW, and the hub says the current one to every head that
            // attaches or resyncs (`Inner::activity_now`). Dropped for `HeldResults`' reason.
            SessionEvent::ActivityChanged { .. } => None,
            // A retry series is true NOW and said again after every snapshot: a replayed one would
            // draw the row at a count it has already passed, in a series that may be over.
            SessionEvent::ModelRetry { .. } => None,
            // A wait for a first byte is true NOW and belongs to a send that has since either
            // answered or failed: nothing about it survives a replay.
            SessionEvent::FirstByte { .. } => None,
            // A fill's progress, a compaction's, and the door's queue depth: each is true NOW, and
            // what survives is the residue [`is_interactive`] names - the rows the fill appended,
            // the fork and the `compacted` warning, the request the door served. Not counted: the
            // report's fields are on the wire.
            SessionEvent::Filling { .. }
            | SessionEvent::CompactionProgress { .. }
            | SessionEvent::DoorQueue { .. }
            // A pane's view is the answer to a look, and a look from four minutes ago describes
            // four minutes ago; a head asks again when the operator opens the pane.
            | SessionEvent::PluginPane { .. }
            | SessionEvent::PluginPaneGone { .. }
            // An operator `!` run's prompt and a screen a tool asked for both name a live `req_id`
            // for something that has moved on. Neither is owed to a replay: the way in for the
            // prompt is `!send`, for the screen the tool's own request.
            | SessionEvent::PromptRequested { .. }
            | SessionEvent::ScreenRequested { .. } => None,
            // An unsettled request survives the scrub. It is still owed an answer
            // and the reattaching head is who owes it.
            _ => {
                debug_assert!(
                    !is_interactive(&env.event)
                        || matches!(env.event, SessionEvent::DecisionRequested { .. }),
                    "BUG: {} reached the stored projection unhandled. \
                     `is_interactive` and `keep` must classify the same set.",
                    env.event.kind()
                );
                Some(env.clone())
            }
        }
    }

    pub fn report(&self) -> ScrubReport {
        self.report
    }
}

/// Project a window for replay, returning what survived and what was stripped.
pub fn scrub_replay<'a>(
    all: impl Iterator<Item = &'a Envelope>,
    window: &[Envelope],
) -> (Vec<Envelope>, ScrubReport) {
    let mut p = StoredProjection::of(all);
    let kept: Vec<Envelope> = window.iter().filter_map(|e| p.keep(e)).collect();
    (kept, p.report())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Decider, OnTimeout};
    use crate::log::{LogBounds, SessionLog};
    use crate::testing::{answered, progress, requested, tokens_generated, tool_progress, warn};

    fn log_with_a_settled_decision() -> SessionLog {
        let mut log = SessionLog::new("s", LogBounds::default());
        log.append(warn("before"));
        log.append(requested("r1", "run `rm -rf /`"));
        log.append(progress("t1"));
        log.append(tokens_generated("t1", 7));
        log.append(answered("r1", "deny"));
        log.append(tool_progress("c1", "12 of 400 lines"));
        log.append(warn("after"));
        log
    }

    #[test]
    fn a_settled_decision_replays_as_its_outcome_and_never_as_a_prompt() {
        let log = log_with_a_settled_decision();
        let window: Vec<_> = log.retained().cloned().collect();
        let (kept, report) = scrub_replay(log.retained(), &window);

        assert!(
            !kept
                .iter()
                .any(|e| matches!(e.event, SessionEvent::DecisionRequested { .. })),
            "a replayed prompt is a decision answered twice"
        );
        assert!(
            kept.iter()
                .any(|e| matches!(e.event, SessionEvent::DecisionAnswered { .. })),
            "the outcome is what survives"
        );
        assert_eq!(report.settled_decisions, 1);
        assert_eq!(report.prompt_progress, 1);
        assert_eq!(report.tokens_generated, 1);
        assert_eq!(report.tool_progress, 1);
        assert_eq!(report.total(), 4);
    }

    #[test]
    fn an_unsettled_decision_survives_because_it_is_still_owed_an_answer() {
        let mut log = SessionLog::new("s", LogBounds::default());
        log.append(requested("r9", "write to /etc/hosts"));
        let window: Vec<_> = log.retained().cloned().collect();
        let (kept, report) = scrub_replay(log.retained(), &window);
        assert_eq!(kept.len(), 1);
        assert_eq!(report.settled_decisions, 0);
    }

    #[test]
    fn a_job_settlement_survives_the_scrub_because_it_is_the_only_record_of_it() {
        // A background job settles between turns, when nothing else is publishing: scrubbing it
        // would put every head's picture of the job back at "running" forever.
        let mut log = SessionLog::new("s", LogBounds::default());
        log.append(SessionEvent::JobSettled {
            job: "j3".into(),
            state: "exited 0".into(),
            produced: 512,
            elapsed_ms: 1_400,
            edits: Vec::new(),
        });
        let window: Vec<_> = log.retained().cloned().collect();
        let (kept, report) = scrub_replay(log.retained(), &window);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(report.is_empty(), "{report:?}");
        assert!(
            matches!(&kept[0].event, SessionEvent::JobSettled { job, state, .. } if job == "j3" && state == "exited 0"),
            "{:?}",
            kept[0].event
        );
    }

    #[test]
    fn a_job_output_window_is_stripped_from_the_replay_and_the_count_travels() {
        // A window is what the job had written when the head asked, so a replay states a now that
        // has moved. Dropped and counted, so "busy" and "quiet" stay distinguishable.
        let mut log = SessionLog::new("s", LogBounds::default());
        log.append(SessionEvent::JobOutput {
            job: "j4".into(),
            from: 0,
            to: 10,
            produced: 10,
            dropped: 0,
            state: "exited 0".into(),
            never_ran: false,
            lines: vec!["hello".into()],
            next: None,
        });
        let window: Vec<_> = log.retained().cloned().collect();
        let (kept, report) = scrub_replay(log.retained(), &window);
        assert!(
            kept.is_empty(),
            "a replayed window is a lie about now: {kept:?}"
        );
        assert_eq!(report.job_output, 1);
    }

    #[test]
    fn settledness_is_learned_from_the_whole_log_not_only_from_the_window() {
        // The answer is at seq 4; a head resuming from seq 4 gets a window that starts after it,
        // so the whole-log pre-pass is what knows the request at seq 2 settled.
        let log = log_with_a_settled_decision();
        let p = StoredProjection::of(log.retained());
        assert!(p.is_settled("r1"));
        assert!(matches!(
            p.outcome("r1"),
            Some(DecisionOutcome::Selected { option_id }) if option_id == "deny"
        ));
    }

    #[test]
    fn the_stored_projection_strips_what_the_predicate_calls_interactive() {
        // `keep` is a second match over the same rule, and an interactive variant with no arm of
        // its own falls through to the catch-all: replayed in a release build, an assert in a
        // debug one. One of each, so the two matches cannot drift - the only interactive frame a
        // replay may carry is an unsettled request, which is still owed its answer.
        let mut log = SessionLog::new("s", LogBounds::default());
        for e in crate::testing::one_of_each() {
            log.append(e);
        }
        let mut p = StoredProjection::default();
        for env in log.retained() {
            let stripped = p.keep(env).is_none();
            if is_interactive(&env.event) {
                assert!(
                    stripped || matches!(env.event, SessionEvent::DecisionRequested { .. }),
                    "{} is interactive and a replay still carries it",
                    env.event.kind()
                );
            } else {
                assert!(
                    !stripped,
                    "{} is durable and a replay dropped it",
                    env.event.kind()
                );
            }
        }
    }

    #[test]
    fn the_predicate_is_the_only_place_the_rule_lives() {
        // Every variant is classified. If a new one is added the match in
        // `is_interactive` fails to compile, which is the point.
        for e in crate::testing::one_of_each() {
            let interactive = is_interactive(&e);
            let expected = matches!(
                e,
                SessionEvent::PromptProgress { .. }
                    | SessionEvent::TokensGenerated { .. }
                    | SessionEvent::ToolProgress { .. }
                    | SessionEvent::DecisionRequested { .. }
                    | SessionEvent::JobOutput { .. }
                    | SessionEvent::SeatJobOutput { .. }
                    // What the session is waiting on is true NOW: a replayed one would describe a
                    // session that may since have gone quiet, and the hub says the current one
                    // after every snapshot, gap and resync (`Inner::activity_now`).
                    | SessionEvent::ActivityChanged { .. }
                    // A retry series, for `ActivityChanged`'s reason and one more: its value is a
                    // count and a clock, so a replay draws a row the series has already passed.
                    | SessionEvent::ModelRetry { .. }
                    // A wait for a first byte is true NOW: the send it describes has since
                    // either answered or failed, so a replay would draw a screen waiting on
                    // nothing.
                    | SessionEvent::FirstByte { .. }
                    // The door's queue depth is the same claim one stage earlier: the request it
                    // counted has been served by the time a replay runs.
                    | SessionEvent::DoorQueue { .. }
                    // Ephemeral for the same reason `JobOutput` is: a window is what the job had
                    // written, and a held count is what was held at that moment. Neither is
                    // durable and neither is drawn from a replay.
                    | SessionEvent::Filling { .. }
                    | SessionEvent::CompactionProgress { .. }
                    | SessionEvent::HeldResults { .. }
                    | SessionEvent::PluginPane { .. }
                    | SessionEvent::PluginPaneGone { .. }
                    | SessionEvent::SecretRequested { .. }
                    | SessionEvent::PromptRequested { .. }
                    | SessionEvent::ScreenRequested { .. }
            );
            assert_eq!(interactive, expected, "{}", e.kind());
        }
    }

    #[test]
    fn a_decision_that_timed_out_is_settled_and_is_not_re_asked() {
        let mut log = SessionLog::new("s", LogBounds::default());
        log.append(SessionEvent::DecisionRequested {
            write_targets: Vec::new(),
            edits: Vec::new(),
            req_id: "r2".into(),
            kind: "exec".into(),
            call_id: None,
            access: String::new(),
            summary: "run it".into(),
            target: String::new(),
            detail: String::new(),
            options: vec![],
            options_note: String::new(),
            choices: vec![],
            because: String::new(),
            advice: None,
            subagent: None,
            shadow: None,
            deadline: Some(1),
            on_timeout: OnTimeout::Deny,
        });
        log.append(SessionEvent::DecisionAnswered {
            req_id: "r2".into(),
            outcome: DecisionOutcome::TimedOut,
            by: Decider {
                kind: "timeout".into(),
                identity: String::new(),
            },
            basis: "deadline passed".into(),
            late: false,
        });
        let window: Vec<_> = log.retained().cloned().collect();
        let (kept, _) = scrub_replay(log.retained(), &window);
        assert_eq!(kept.len(), 1);
        assert!(matches!(
            kept[0].event,
            SessionEvent::DecisionAnswered { .. }
        ));
    }
}
