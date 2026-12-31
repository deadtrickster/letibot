//! Events about work this session started: a subagent's state, a background job settling
//! or writing output.

use super::*;
use letibot_sessionlog::event::SessionEvent;

/// How many settled jobs this head keeps a diff for. A session that settles a hundred jobs settles
/// them over hours, and the row of the hundredth is scrolled so far back that nobody reaches it.
const JOB_EDITS_KEPT: usize = 64;

impl App {
    /// Work this session started: a subagent's state, a job settling or writing output. One family of
    /// [`App::event`]'s arms, moved here verbatim; `event` hands it only these variants.
    pub(crate) fn on_child_event(&mut self, e: SessionEvent, ts: u64) -> Disposition {
        match e {
            // A subagent spawn/finish. Fold into the tree, replacing the row with the
            // same session id, so `running` becomes `done` rather than a second line.
            SessionEvent::Subagent {
                subagent_id,
                state,
                prompt,
                role,
                task,
                model,
                answer,
                slug,
            } => {
                // The merge queue's reviewer is not one of this session's subagents: the daemon
                // starts it here so its approvals have a head to reach, but nobody here asked
                // for it, so it stays out of the pane and the count. The same test refuses the
                // tree's shadow and the notes keeper - see `letibot_sessionlog::is_daemon_helper`,
                // whose marks are what this builds out of the event: its id, its seat, and the
                // brief its title was cut from. What the event does not carry is *not said*
                // (its origin, its parent), and no arm of that test reads either.
                let marks = letibot_sessionlog::GroupRow {
                    id: &subagent_id,
                    parent: None,
                    origin: letibot_sessionlog::SessionOrigin::Operator,
                    role: Some(role.as_str()).filter(|r| !r.is_empty()),
                    title: &prompt,
                };
                if letibot_sessionlog::is_daemon_helper(&marks) {
                    self.subagents.retain(|s| s.session_id != subagent_id);
                    return Disposition::Filtered;
                }
                // The event's own word for the instant: it publishes `running` when the child's
                // harness comes up, so `running` is the one state it names in which a turn is
                // generating.
                let generating = state == "running";
                if let Some(row) = self
                    .subagents
                    .iter_mut()
                    .find(|s| s.session_id == subagent_id)
                {
                    // A field the event does not carry is *not said* and never erases what this
                    // head already knows. The daemon publishes a child's own model moves as an
                    // event that names the model and nothing else (the child cannot speak for its
                    // prompt, its state or its answer - those are the parent's), so an empty string
                    // here is silence about that field, which is the rule `slug` already kept.
                    if !state.is_empty() {
                        row.state = state;
                        row.generating = generating;
                    }
                    if !prompt.is_empty() {
                        row.prompt = prompt;
                    }
                    if !role.is_empty() {
                        row.role = role;
                    }
                    if !task.is_empty() {
                        row.task = task;
                    }
                    if !model.is_empty() {
                        row.model = model;
                    }
                    if answer.is_some() {
                        row.answer = answer;
                    }
                    // An empty name is an older daemon's silence, not a rename: it does not
                    // erase a name the list already gave this row.
                    if !slug.is_empty() {
                        row.slug = slug;
                    }
                } else if state.is_empty() {
                    // Nothing said, and no row to say it about: a model-only event for a child this
                    // head never saw a spawn for is not a row either.
                    return Disposition::Filtered;
                } else {
                    self.subagents.push(SubagentState {
                        session_id: subagent_id,
                        state,
                        generating,
                        prompt,
                        role,
                        task,
                        model,
                        answer,
                        // When this head heard of it, which is the best a spawn event can say.
                        // `fold_subagents` replaces it with the daemon's own `created_ms` the
                        // moment a list carrying the child arrives.
                        spawned_ms: ts,
                        slug,
                    });
                }
                Disposition::Filtered
            }
            SessionEvent::JobSettled { job, edits, .. } => {
                // The daemon owns the table: the settlement only says to ask again. The count drops
                // by one here, because a job settled in an unwatched turn has no pane row to count
                // from.
                self.queued.push(Action::ListJobs);
                // What it changed while it ran, measured by the daemon between spawn and
                // settlement; the completion's row draws the diff.
                if !edits.is_empty() {
                    self.job_edits.insert(job, edits);
                    // Bounded like the completed handles: a session that settled a hundred jobs
                    // keeps the last `JOB_EDITS_KEPT`, because an older one's row is scrolled so
                    // far back that the reader has long stopped scrolling.
                    while self.job_edits.len() > JOB_EDITS_KEPT {
                        let oldest = self.job_edits.keys().next().cloned().unwrap_or_default();
                        self.job_edits.remove(&oldest);
                    }
                }
                Disposition::Filtered
            }
            // A job's output, the answer to the jobs pane's Enter. Not folded into any view:
            // only the pane that asked has anywhere to put it, and it is ephemeral, so no late
            // head replays one.
            SessionEvent::JobOutput {
                job,
                from,
                to,
                produced,
                dropped,
                state,
                never_ran,
                lines,
                next,
            } => {
                // The end of a job's output, for its completion notice: a window that reaches
                // the job's end (`next` is `None` and it holds bytes) is the job's tail, whoever
                // asked; a window that does not says nothing about the end.
                let pane_reading = self
                    .job_out
                    .as_ref()
                    .is_some_and(|v| v.job == job && (v.loading || v.polling));
                let asked = matches!(
                    self.job_tails.get(&job),
                    Some(crate::ui::transcript::job_card::JobTail::Asked)
                );
                let at_end = next.is_none() && to > from;
                if at_end || (asked && !pane_reading) {
                    let tail = if at_end {
                        crate::ui::transcript::job_card::JobTail::Lines(
                            lines
                                .iter()
                                .map(|l| letibot_ui::text::without_control(l))
                                .collect(),
                        )
                    } else if produced == 0 {
                        crate::ui::transcript::job_card::JobTail::Lines(Vec::new())
                    } else {
                        crate::ui::transcript::job_card::JobTail::Gone(format!(
                            "this session no longer holds what it wrote ({produced} bytes); \
                             the record says {state}"
                        ))
                    };
                    self.job_tail_landed(&job, tail);
                }
                // The notice's own ask is answered here and goes no further - unless the
                // jobs pane is waiting on the same job, whose window this then is.
                if asked && !pane_reading {
                    return Disposition::Rendered;
                }
                // Taken only when a window is open for *this* job: a head here may
                // have closed the pane with Esc before the reply landed, and a
                // window for a job nobody is looking at is nothing to keep.
                let now = self.now_ms;
                if let Some(v) = self.job_out.as_mut()
                    && v.job == job
                {
                    // The follow's interval runs from the answer, not the ask: a slow daemon
                    // is asked once a second after it answers, never more often than it can.
                    v.asked_ms = now;
                    v.state = state;
                    v.never_ran = never_ran;
                    v.from = from;
                    v.to = to;
                    v.produced = produced;
                    v.dropped = dropped;
                    v.lines = lines;
                    v.next = next;
                    v.loading = false;
                    v.polling = false;
                    v.error = None;
                    // A window lands at its tail: a fresh page, or a re-read of
                    // a running job, should show what it just wrote. `back` is left
                    // alone, so ← still walks the pages the reader came through.
                    v.scroll = 0;
                    return Disposition::Rendered;
                }
                Disposition::Filtered
            }
            // A Claude Code seat's own job window, the answer to the pane's ask by seat and handle
            // (`docs/seat-job-output.md`). No completion notice, no job tail and no job table here:
            // the seat's job is not this session's, and the pane is the only place it is drawn.
            SessionEvent::SeatJobOutput {
                seat,
                job,
                command,
                from,
                to,
                produced,
                dropped,
                state,
                running,
                lines,
                next,
                ..
            } => {
                let now = self.now_ms;
                // Taken only when a window is open for THIS seat's job: a handle names a job in
                // every seat, so the seat is half of the identity. A head that closed the pane
                // with Esc keeps nothing.
                if let Some(v) = self.job_out.as_mut()
                    && v.job == job
                    && v.seat.as_deref() == Some(seat.as_str())
                {
                    v.asked_ms = now;
                    v.command = command;
                    // The seat's own word while it is alive is `running`; an ended one's is the
                    // stored ending, which is what the header draws beside the offsets.
                    v.state = if running {
                        "running".into()
                    } else {
                        state
                    };
                    v.from = from;
                    v.to = to;
                    v.produced = produced;
                    v.dropped = dropped;
                    v.lines = lines;
                    v.next = next;
                    v.loading = false;
                    v.polling = false;
                    v.error = None;
                    v.scroll = 0;
                    return Disposition::Rendered;
                }
                Disposition::Filtered
            }
            _ => unreachable!("on_child_event was handed an event it does not handle"),
        }
    }
}
