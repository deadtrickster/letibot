//! Events about the turn: it started, streamed, generated tokens, compacted, finished, failed or
//! was interrupted.

use super::*;
use letibot_sessionlog::activity::{Activity, Waiting};
use letibot_sessionlog::event::{DeltaTarget, SessionEvent};
use letibot_sessionlog::view::TurnState;
use letibot_ui::text::without_control_lines;

impl App {
    /// The turn: started, streaming, tokens, compaction, finished, failed, interrupted. `event`
    /// hands this function only these variants.
    pub(crate) fn on_turn_event(&mut self, e: SessionEvent, ts: u64) -> Disposition {
        match e {
            // A fill the daemon NAMED: `what` is the operation in its own words and `done`/`total`
            // its own count, so the head draws the fact rather than inferring a cause - counting
            // rows still lacking a body would name the wrong operation. The line goes at the last.
            SessionEvent::Filling {
                what,
                unit,
                done,
                total,
            } => {
                // A new operation starts the clock; a tick of the same one does not. The fork names
                // its render and its write separately, and each is its own bar from zero.
                if done < total && self.filling.as_ref().is_none_or(|f| f.0 != what) {
                    self.filling_since = self.now_ms;
                }
                self.filling = (done < total).then_some((what, unit, done, total));
                Disposition::Rendered
            }
            // What the session is waiting on: the daemon's own answer to *will this act again by
            // itself*. The last value is the truth - it publishes only on change - and it is drawn as
            // one muted line on the status row, never a transcript row: a fact about now, not when.
            SessionEvent::ActivityChanged { activity } => {
                // A QUIET value is the daemon saying the prompt is over, and it outranks a round's
                // `ends_turn: false`. Only quiet: a card open mid-turn hides the turn from the list
                // rather than ending anything, and a session owed a turn is not ended either.
                if activity.is_quiet()
                    && let Some(t) = self.turn.as_mut()
                {
                    t.ends_turn = Some(true);
                }
                if activity != self.activity {
                    self.activity_since_ms = (ts > 0).then_some(ts);
                }
                // The monitor table rides the `Jobs` answer, and a head that never asks keeps
                // drawing the one it attached with. Ask the way a job event does; the answer
                // restates every monitor.
                if monitor_table_moved(&self.activity, &activity) {
                    self.queued.push(Action::ListJobs);
                }
                self.activity = activity;
                Disposition::Control
            }
            // The held counts, replaced whole: the daemon sends the set as it is now every time it
            // changes, so the last one is the truth and all zeros is nothing held.
            SessionEvent::HeldResults {
                jobs,
                subagents,
                failed,
                room,
            } => {
                self.held =
                    (jobs + subagents + room > 0).then_some((jobs, subagents, failed, room));
                Disposition::Rendered
            }
            SessionEvent::CompactionProgress {
                half,
                halves,
                prompt_tokens,
                model_prompt,
                processed: _,
                written,
                unit,
                tail,
                progress,
            } => {
                // Stored in its own field, which is the point of the event: `self.turn.progress` is
                // the SESSION's turn, and a scratch summary's numbers landing there is the mislabel the
                // progress line was once traded away to avoid. Nothing else writes this one.
                if self.compacting.is_none() {
                    self.compacting_since = self.now_ms;
                }
                // A half's frames are its own: the next half opens an empty window. A publish that
                // repeats the last frame is not a second sample of it - the writing phase sends one
                // per token.
                let same_half = self.compacting.as_ref().is_some_and(|c| c.half == half);
                let mut prefill = match self.compacting.take() {
                    Some(c) if same_half => c.prefill,
                    _ => letibot_sessionlog::prefill::PrefillWindow::new(),
                };
                if let Some(frame) = progress
                    && prefill.frame() != Some(frame)
                {
                    prefill.observe(frame, ts, 0);
                }
                self.compacting = Some(CompactionLine {
                    half,
                    halves,
                    prompt_tokens,
                    // The daemon's own word on the half's size, every frame: no sticky value here,
                    // because the next half has a prompt of its own and the estimate is of it.
                    model_prompt,
                    prefill,
                    written,
                    unit: unit.clone(),
                });
                // And the text behind the counter, in the field the view reads: the counter is a
                // door now, and a door onto nothing would be worse than no door.
                self.summary_moved(tail, half, halves, written, unit);
                Disposition::Rendered
            }
            SessionEvent::TurnStarted {
                turn_id,
                model,
                ledger_head: _,
                // The WHOLE turn's start, when the emitter knows it: this event fires once per ROUND,
                // so a clock taken from `ts` restarted the header at every round. `ts` stays the
                // fallback for a turn nobody measured - a snapshot, a hand-emitted test event.
                began_ms,
            } => {
                // Asked *before* the pane is replaced. The rows that stop being
                // drawn live are the previous turn's, and once its pane is gone
                // there is nothing left to ask which they were.
                // A new round's first piece of text is shown at once, as the turn's first was.
                self.reset_stream();
                let stale_from = self.turn_first_row();
                let previous = self.turn.as_ref();
                // A boundary the head has ALREADY HAD: a frame may arrive twice, and rebuilding the
                // pane is not idempotent - the round's stream is state the event cannot restore, so a
                // second copy throws its work away. `turn_id` is minted per round: equal ids are one.
                if !turn_id.is_empty() && previous.is_some_and(|t| t.turn_id == turn_id) {
                    return Disposition::Filtered;
                }
                self.model = model.clone();
                // Stamped, so the header can prefer this over a settings row it read
                // earlier at attach. See `model_from_live_at`.
                self.model_from_live_at = self.seq;
                // Which boundary is this? `began_ms` is the only thing on the wire that tells the
                // next ROUND of a prompt from a new PROMPT, so an unmeasured one (a wake turn) over
                // a turn still RUNNING is the same run: the operator's own row ends a run, not this.
                let same_turn = match began_ms {
                    Some(b) => previous.is_some_and(|t| t.started_ms == b),
                    None => previous.is_some_and(|t| matches!(t.state, Some(TurnState::Running))),
                };
                // The clock is never restarted by an event that carries no clock: a boundary with no
                // `began_ms` leaves the base where it was, so the row counts from the prompt that is
                // running. `ts` is the base only for a turn nobody measured at all.
                let started = match (began_ms, same_turn) {
                    (Some(b), _) => b,
                    (None, true) => previous.map(|t| t.started_ms).unwrap_or(ts),
                    (None, false) => ts,
                };
                let turn_rows = if same_turn {
                    previous.map(|t| t.turn_rows.clone()).unwrap_or_default()
                } else {
                    Vec::new()
                };
                // A new prompt's turn closes the previous block: its row is either already in
                // `items` or still the pending echo drawn above the pane.
                let pending_echo = self.pending_prompts.first().cloned();
                let prompt_row = self.items.last().is_some_and(|it| it.kind == "user");
                let opened_by_prompt = !same_turn && (pending_echo.is_some() || prompt_row);
                // Where this turn opened: the previous turn's ending, kept or arriving late, is
                // filed here, ahead of the prompt that opened this one.
                let opened_at = match previous {
                    Some(t) if same_turn => t.opened_at,
                    _ => self.items.len() - usize::from(prompt_row),
                };
                let live_from = if same_turn {
                    previous.and_then(|t| t.live_from)
                } else if opened_by_prompt {
                    Some(self.items.len())
                } else {
                    None
                };
                // The ending the pane drew goes with the pane unless it is filed: kept at the seam
                // after the turn's rows, ahead of the prompt that opened this one.
                let ended = previous
                    .filter(|t| !same_turn && t.state.as_ref().is_some_and(ending_is_news))
                    .map(|t| (t.turn_id.clone(), t.state.clone()));
                if !same_turn {
                    self.turn_prompt_echo = if opened_by_prompt { pending_echo } else { None };
                }
                // A kept ending is a boundary for this turn's live work too: a turn no prompt
                // opened would otherwise count its work into the stopped turn's run above the line.
                let filed_at = previous.and_then(|t| t.ending_at);
                let live_from = match ended {
                    Some((ended_id, Some(state))) if filed_at.is_none() => {
                        self.file_ending(opened_at, ended_id, state);
                        live_from.or(Some(opened_at))
                    }
                    _ => live_from.or(filed_at),
                };
                self.turn = Some(TurnPane {
                    turn_id,
                    state: Some(TurnState::Running),
                    started_ms: started,
                    // The ROUND's own start on the log's clock, beside the turn's: a prefill belongs
                    // to a round, and its first frame's wait is measured from here.
                    round_ms: ts,
                    last_ms: started,
                    turn_rows,
                    live_from,
                    opened_at,
                    ..TurnPane::default()
                });
                // The pane's half goes on EVERY boundary: a lift on `LIVE_RUN` belongs to the round
                // that is over, and `same_turn` is a guess a state reset must not rest on. A panel on
                // a run of ROWS is the reader's, and only a new prompt - a new subject - closes it.
                if !same_turn || self.payload_sel.as_deref() == Some(runclick::LIVE_RUN) {
                    self.drop_lift();
                }
                // The pane leaving hands its calls back to the previous turn's rows, which now own
                // everything they proposed. The history is cached, so it is invalidated from the first
                // row that pane owned - the only part of it that can render differently now.
                if let Some(k) = stale_from {
                    self.invalidate_history_from(k);
                }
                Disposition::Rendered
            }
            SessionEvent::PromptProgress { progress, .. } => {
                // The door says where this request stands; the daemon's guess is older news.
                if progress.estimated && self.door_queue.as_ref().is_some_and(|q| q.place.is_some())
                {
                    return Disposition::Filtered;
                }
                if let Some(t) = self.turn.as_mut() {
                    // The window is fed the envelope's clock as well as the frame: the frame says
                    // how far the prompt got, the envelope when it arrived, and the wait before the
                    // first frame is the second of those against the ROUND's own start.
                    let round = t.round_ms;
                    if progress.estimated {
                        // The daemon's guess at a door that says nothing about its own prefill. It
                        // draws the row and it ends the wait for a first byte, but it is not a
                        // measurement: feeding it to the window would make this head's rate a copy of
                        // the guess, which is itself derived from a rate.
                        t.progress = Some(progress);
                        t.prefill_estimated = true;
                    } else {
                        t.prefill.observe(progress, ts, round);
                        t.progress = Some(progress);
                        // A frame off the door takes over from the guess, whichever came first.
                        t.prefill_estimated = false;
                    }
                }
                // A prefill frame IS the door speaking: the wait for a first byte is over, and the
                // row is the prefill's from here. The bar it starts comes down on the
                // round's first streamed byte instead - see [`App::first_byte_of_round`].
                self.end_the_wait_row();
                // Shown on the status line, not in the transcript - which is what a
                // progress frame is for. It counts as rendered because it does
                // change the screen.
                Disposition::Rendered
            }
            SessionEvent::TokensGenerated { turn_id, tokens } => {
                let Some(t) = self.turn.as_mut() else {
                    return Disposition::Filtered;
                };
                if t.turn_id != turn_id {
                    return Disposition::Filtered;
                }
                // The row draws the count and its rate while one is in flight; a snapshot's
                // zero clock keeps it off the row as it did before.
                let at = if ts > 0 { ts } else { self.now_ms };
                if tokens > t.generated_tokens {
                    if t.gen_started_ms == 0 {
                        t.gen_started_ms = at;
                    }
                    t.generated_tokens = tokens;
                    t.gen_last_ms = at;
                }
                // A generation counter only moves once the door is producing, so the round has
                // its first byte: the same moment, the same door.
                self.first_byte_of_round();
                Disposition::Rendered
            }
            SessionEvent::FirstByte {
                model,
                host: _,
                tokens,
                cold,
                attempt,
                of,
                deadline_ms,
            } => {
                // The prompt is out and nothing has come back. One of these per SEND: a retry
                // sends another with its own place in the ladder, so the row is replaced and never
                // added to. `ts` is the head's clock for this attempt, and the reason the row can
                // say `45s of 2m` while not one byte of the answer exists yet.
                // A fresh send knows nothing about the line in front of it: the door says that again
                // if it is still holding requests, and a depth read for the previous attempt is a
                // sentence about a prompt that is no longer out.
                self.door_queue = None;
                // The round is out, so it is no longer waiting for a seat.
                self.seat_wait = None;
                self.first_byte = Some(FirstByteWait {
                    model,
                    tokens,
                    cold,
                    attempt,
                    of,
                    deadline_ms,
                    since_ms: ts,
                });
                Disposition::Rendered
            }
            // The door says how many requests it is holding for a slot. Live-only, exactly like the
            // wait row it decorates: a head that attaches into the middle of a wait reads nothing and
            // says nothing, as it does for `FirstByte`. `0` is the door saying the line is empty - the
            // clause goes down, and the wait row keeps whatever else it had.
            SessionEvent::DoorQueue {
                queued,
                host,
                place,
                seats,
            } => {
                // A request in line has no prefill: a bar drawn before the door spoke was a guess,
                // or, under a place of our own, another request's counters.
                if let Some(t) = self.turn.as_mut()
                    && (place.is_some() || (queued > 0 && t.prefill_estimated))
                {
                    t.progress = None;
                    t.prefill_estimated = false;
                }
                self.door_queue = (queued > 0 || place.is_some()).then_some(DoorLine {
                    queued,
                    host,
                    place,
                    seats,
                });
                Disposition::Rendered
            }
            SessionEvent::Delta {
                target,
                text,
                turn_id,
            } => {
                // Is this pane's round? Asked before anything is cleared, and on its own borrow so
                // the door below may take the head: another round's delta ends neither this
                // one's prefill nor its wait.
                let Some(pane) = self.turn.as_ref() else {
                    return Disposition::Filtered;
                };
                if pane.turn_id != turn_id {
                    if std::env::var("LETIBOT_MARKER_DEBUG").is_ok() {
                        eprintln!(
                            "MARKER delta REFUSED: pane={:?} delta={:?} target={:?} bytes={}",
                            pane.turn_id,
                            turn_id,
                            target,
                            text.len()
                        );
                    }
                    return Disposition::Filtered;
                }
                // A byte of the answer (or of the thinking) is the door speaking: the wait is
                // over, and so is the round's prefill - whatever the server's last frame said.
                self.first_byte_of_round();
                let Some(t) = self.turn.as_mut() else {
                    return Disposition::Filtered;
                };
                match target {
                    DeltaTarget::Text => {
                        // Model prose is content this head did not author: a control byte it emits
                        // or copies out of a file is an instruction to the operator's terminal. It is
                        // sanitised here because the frozen-prefix lexer cannot un-freeze a byte.
                        let text = without_control_lines(&text);
                        t.last_channel = Some(DeltaTarget::Text);
                        self.stream_in(DeltaTarget::Text, &text);
                        Disposition::Rendered
                    }
                    DeltaTarget::Reasoning => {
                        // Accumulated at every rung, drawn only where the rung shows it: `conversation`
                        // hides the working, it does not discard it, so the text has to be here to be
                        // counted, drawn when the reader opens the run, and there when they change rung.
                        if t.think_started_ms == 0 {
                            t.think_started_ms = ts;
                        }
                        t.think_last_ms = ts;
                        // The same rule as the answer above: reasoning is the model's own text and
                        // reaches the glass through the markdown renderer. And it counts - on a
                        // `messages` backend this is the channel that streams from the first second.
                        let text = without_control_lines(&text);
                        t.last_channel = Some(DeltaTarget::Reasoning);
                        self.stream_in(DeltaTarget::Reasoning, &text);
                        // The `thinking` switch, not a rung comparison: a set that hides the reasoning
                        // rows cannot count them as rendered, which `>= Normal` got wrong at the bottom
                        // rung.
                        if self.visibility.shows(Show::Thinking) {
                            Disposition::Rendered
                        } else {
                            Disposition::Filtered
                        }
                    }
                    // Never `t.text`: this is the markup, and the channel exists because the default
                    // view does not show it. It is reachable through `ctrl-x`, so it is sanitised where
                    // it is drawn (`raw_call_lines`) rather than here.
                    DeltaTarget::ToolCall => {
                        // The other channel that arrives and that the row could not see - and the one
                        // an agentic round is made of: a call's arguments come as deltas, and the row
                        // sat at a frozen number while thousands of tokens of this went by.
                        t.raw_call.push_str(&text);
                        t.writing_call = true;
                        t.last_channel = Some(DeltaTarget::ToolCall);
                        Disposition::Rendered
                    }
                }
            }
            SessionEvent::TurnFinished {
                turn_id,
                finish_reason,
                usage,
                timings,
                ends_turn,
                prefix_check,
                dialect_template_sha,
                ..
            } => {
                // Kept on the head, not only on the pane: the header says how much context the
                // conversation carries, and that is asked between turns, when the pane may have been
                // superseded by the transcript. The turn measured its own cache, so the number is real.
                self.usage = Some(usage);
                // A finished round's count is the model's measured prompt, not the ledger estimate.
                self.context_estimated = false;
                // The round is over, so no wait for its first byte is left to draw.
                self.end_the_wait_row();
                // The model answered, so an endpoint fault that stood before it is over: the alarm is a
                // condition and the answered turn is the proof it ended.
                if matches!(
                    finish_reason,
                    letibot_sessionlog::event::FinishReason::Eos
                        | letibot_sessionlog::event::FinishReason::Word
                ) {
                    self.end_endpoint_faults();
                }
                // Summed as the turns land. A turn with no cost - a local server, or a metered model
                // nothing prices - adds nothing and does not light the meter: free and unpriced are
                // both "no number", and `$0.0000` on every local header would be noise.
                if let Some(c) = usage.cost_micros_usd {
                    self.spent_micros += c;
                    self.spent_seen = true;
                }
                self.usage_cache_measured = true;
                self.last_timings = Some(timings);
                // The ending's own record of what the engine measured: a head that cannot read the
                // check reads zero reuse as a prompt that diverged, and the sha names the dialect it
                // was measured under. Read by `/status`; never derived from the numbers here.
                self.prefix_check = prefix_check;
                self.dialect_template_sha = dialect_template_sha;
                // The count is re-read at the turn's end: a job already running when this head
                // attached is announced by no event at all - the `ToolFinished` that started it came
                // before the attach, and a `JobSettled` may be an hour away.
                self.queued.push(Action::ListJobs);
                // A daemon that sends `TurnEnded` ends the prompt there; only an older one's
                // `ends_turn` is its ending.
                let ends_turn = ends_turn
                    && self
                        .daemon_protocol
                        .is_none_or(|p| p < letibot_sessionlog::TURN_ENDED_SINCE);
                if let Some(t) = self.turn.as_mut()
                    && same_round(&t.turn_id, &turn_id)
                {
                    t.progress = None;
                    // The row reads this in `turn_busy`, so a round boundary does not stand it down.
                    t.ends_turn = Some(ends_turn);
                    t.state = Some(TurnState::Finished {
                        finish_reason,
                        usage,
                        timings,
                        ends_turn,
                    });
                }
                // What the live pane had lifted stays lifted on the rows this round left.
                self.carry_live_open();
                // A quick ask's tint is about a turn, not a file: the prompt it was asked in has
                // had its answer, so the range stops being marked as the one that was sent.
                if ends_turn {
                    self.asks_answered();
                    self.turn_ended_ts = self.turn_ended_ts.max(ts);
                }
                // A terminal state hands the turn's calls back to the transcript, which does not draw
                // them while the pane is up. The history is cached, so it is invalidated from the first
                // row the pane owned - the only part that can render differently now.
                self.invalidate_turn_rows();
                Disposition::Rendered
            }
            SessionEvent::TurnEnded { turn_id } => {
                if let Some(t) = self.turn.as_mut()
                    && t.turn_id == turn_id
                {
                    t.ends_turn = Some(true);
                    if let Some(TurnState::Finished { ends_turn, .. }) = t.state.as_mut() {
                        *ends_turn = true;
                    }
                }
                self.turn_ended_ts = self.turn_ended_ts.max(ts);
                self.asks_answered();
                self.invalidate_turn_rows();
                // The prompt is over: nothing is waiting for a first byte.
                self.end_the_wait_row();
                Disposition::Rendered
            }
            // The terminal event for a failed turn. Without it `TurnState` stayed `Running` and the
            // spinner span at a dead turn; the "nothing received for" line below stays as the
            // disclosure that covers a genuine stall.
            SessionEvent::TurnFailed {
                turn_id,
                error,
                partial_kept,
            } => {
                // A failed round is over; its wait goes with it, or the row would keep counting down
                // a deadline nothing is inside any more. Said before the pane is looked at, because a
                // round that failed has no wait left whatever the pane still holds.
                self.end_the_wait_row();
                let state = TurnState::Failed {
                    error,
                    partial_kept,
                };
                match self.turn.as_mut() {
                    Some(t) if same_round(&t.turn_id, &turn_id) => {
                        t.progress = None;
                        t.ends_turn = Some(true);
                        t.state = Some(state.clone());
                        self.file_a_stop(turn_id, state);
                    }
                    _ => self.late_ending(turn_id, state),
                }
                // A terminal state hands the turn's calls back to the transcript, which does not draw
                // them while the pane is up. The history is cached, so it is invalidated from the first
                // row the pane owned - the only part that can render differently now.
                self.carry_live_open();
                // A failed turn answers nothing, so no reply is coming to keep a tint up for.
                self.asks_answered();
                self.turn_ended_ts = self.turn_ended_ts.max(ts);
                self.invalidate_turn_rows();
                Disposition::Rendered
            }
            SessionEvent::TurnInterrupted {
                turn_id,
                reason,
                partial_kept,
                park,
            } => {
                let state = TurnState::ended_by(&reason, partial_kept, park.as_ref());
                match self.turn.as_mut() {
                    Some(t) if same_round(&t.turn_id, &turn_id) => {
                        t.progress = None;
                        t.ends_turn = Some(true);
                        t.state = Some(state.clone());
                        self.file_a_stop(turn_id, state);
                    }
                    _ => self.late_ending(turn_id, state),
                }
                self.turn_ended_ts = self.turn_ended_ts.max(ts);
                self.end_the_wait_row();
                // A terminal state hands the turn's calls back to the transcript, which does not draw
                // them while the pane is up. The history is cached, so it is invalidated from the first
                // row the pane owned - the only part that can render differently now.
                self.carry_live_open();
                self.invalidate_turn_rows();
                Disposition::Rendered
            }
            _ => unreachable!("on_turn_event was handed an event it does not handle"),
        }
    }
}

/// Is an ending with this id the pane's own? An empty id on either side is a daemon that does not
/// say, and is taken as the pane's.
fn same_round(pane: &str, ended: &str) -> bool {
    pane == ended || pane.is_empty() || ended.is_empty()
}

impl App {
    /// File a turn's ending at the seam where it stopped, once.
    fn file_ending(&mut self, at: usize, turn_id: String, state: TurnState) {
        let n = Note::Ended { turn_id, state };
        if !crate::app::notes::holds(&self.notes, &n) {
            self.file_note_at(at, n);
        }
    }

    /// An operator's stop or an interrupt ends the prompt: it is filed as a row at once, where the
    /// turn's rows end, and the pane stops drawing it. Other endings wait for the next turn, which
    /// may be a retry of the same prompt.
    fn file_a_stop(&mut self, turn_id: String, state: TurnState) {
        let now = match &state {
            TurnState::Interrupted { .. } => ending_is_news(&state),
            TurnState::Failed { error, .. } => {
                crate::ui::transcript::turn::is_stopped_by_you(error)
            }
            _ => false,
        };
        let at = self.items.len();
        let Some(t) = self.turn.as_mut().filter(|t| now && t.ending_at.is_none()) else {
            return;
        };
        t.ending_at = Some(at);
        let id = if t.turn_id.is_empty() {
            turn_id
        } else {
            t.turn_id.clone()
        };
        self.file_ending(at, id, state);
    }

    /// An ending for a turn the pane no longer draws: it goes where the running turn opened, never
    /// onto the running turn's pane.
    fn late_ending(&mut self, turn_id: String, state: TurnState) {
        let Some(t) = self.turn.as_mut() else {
            return;
        };
        if !ending_is_news(&state) {
            return;
        }
        let at = t.opened_at;
        t.live_from = t.live_from.or(Some(at));
        self.file_ending(at, turn_id, state);
        self.invalidate_history_from(at);
    }
}

/// An ending the reader has to see after the next turn starts: a failure, an interrupt, an
/// answer cut short. A park is left out: the reset opens the next turn and says so itself.
fn ending_is_news(s: &TurnState) -> bool {
    use letibot_sessionlog::event::FinishReason as F;
    match s {
        TurnState::Failed { .. } => true,
        TurnState::Interrupted { reason, .. } => {
            !crate::ui::transcript::turn::is_park_reason(reason)
        }
        TurnState::Finished { finish_reason, .. } => {
            matches!(finish_reason, F::Length | F::Aborted | F::Other(_))
        }
        TurnState::Running | TurnState::Parked { .. } => false,
    }
}

/// Whether this activity change says a monitor was declared, retired or fired: a monitor name
/// entering or leaving the wait list, or a delivery newly owed - a fired monitor's wake is a
/// delivery the model has not taken yet. A delivery owed with no name change is a job's
/// settlement, and a job event already asks for the table; asking again costs one answer that
/// restates the same monitors.
fn monitor_names(a: &Activity) -> Vec<&str> {
    a.waiting_on()
        .iter()
        .filter_map(|w| match w {
            Waiting::Monitor(name) => Some(name.as_str()),
            _ => None,
        })
        .collect()
}

fn monitor_table_moved(old: &Activity, new: &Activity) -> bool {
    let owed = |a: &Activity| {
        a.waiting_on()
            .iter()
            .any(|w| matches!(w, Waiting::Delivery))
    };
    monitor_names(old) != monitor_names(new) || (owed(new) && !owed(old))
}
