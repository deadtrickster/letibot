//! Warnings: a diagnostic the daemon raised, routed to the conversation, the notes or the
//! alarm.

use super::*;
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::view::Warned;
use letibot_ui::text::without_control;

/// The daemon's boot steps (`cli::Boot`): `daemon_starting` names the step, `daemon_started`
/// ends it.
pub(crate) const DAEMON_STARTING: &str = "daemon_starting";
pub(crate) const DAEMON_STARTED: &str = "daemon_started";

/// This daemon's binary is older than the store it serves (`store::floor` in
/// `letibot-tokencore`). Said on every attach by `server::seat_in` while it is true, and taken as
/// STATE rather than as a note - see [`App::store_newer`].
pub(crate) const STORE_NEWER: &str = "store_newer";

impl App {
    /// A boot step, taken as the state it is - `true` when `code` was one, so the caller
    /// draws no row for it. The live arm and the snapshot both come here, so a head that attaches
    /// mid-boot (the hub's log replays them) and one that watched it agree.
    pub(crate) fn boot_warning(&mut self, code: &str, detail: &str) -> bool {
        match code {
            DAEMON_STARTING => {
                self.booting = Some(detail.to_string());
                true
            }
            DAEMON_STARTED => {
                self.booting = None;
                true
            }
            _ => false,
        }
    }

    /// The model the daemon says answers now - the `model` row's value, possibly a local alias. One door for the
    /// live arm and a snapshot, and no note: a name is what the header draws, not a finding.
    /// `at` is when this head HEARD it; a replayed row is history and must not outrank the settings row it is older than.
    pub(crate) fn model_set(&mut self, value: &str, at: u64) {
        let model = crate::ui::header::header_model(value);
        if !model.is_empty() {
            self.model = model;
            self.model_from_live_at = at;
        }
    }

    /// A fold has been announced and is running, in the daemon's words for why. One door for the
    /// live warning and for a snapshot's copy of it, so a head that arrives mid-fold draws the
    /// line a head that watched it does. The running phase starts on the announcement, so the
    /// line and its clock are up before the summary turn's first progress, which a cloud model
    /// may take minutes to send.
    pub(crate) fn fold_begins(&mut self, why: &str) {
        self.compacting_why = Some(why.to_string());
        self.compaction_pending = None;
        if self.compacting.is_none() {
            self.compacting_since = self.now_ms;
            self.compacting = Some(CompactionLine {
                half: 1,
                halves: 1,
                prompt_tokens: 0,
                // Nothing is known about the prompt yet — not its size in either unit.
                // The first progress frame brings both, and the row says no count until then.
                model_prompt: None,
                prefill: letibot_sessionlog::prefill::PrefillWindow::new(),
                written: 0,
                unit: "tokens".into(),
            });
        }
    }

    /// A compaction asked for and not yet running, in the daemon's words for what it waits on.
    pub(crate) fn fold_pending(&mut self, waits: &str) {
        self.compaction_pending = Some((waits.to_string(), self.now_ms));
    }

    /// No fold: it was reported, re-seated or cleared, or it failed. The three fields go
    /// together, so no view keeps a reason for a line that is not drawn.
    pub(crate) fn fold_ends(&mut self) {
        self.compacting = None;
        self.compacting_why = None;
        self.compaction_pending = None;
    }

    /// The fold a session this head has not been watching is in, read from that session's OWN
    /// snapshot. A head hears only the session it is seated in, so after a switch its memory says
    /// nothing; and `CompactionProgress` is live-only, so no snapshot can say "still running"
    /// either. What a snapshot can say is the ORDER of the family, and its last word is the
    /// answer: announced and not yet reported is a fold, and one reported while this head was
    /// elsewhere is over however many times it was announced first. The clock starts at the
    /// seating, which is when this head began watching. The family is the live arm's
    /// ([`App::on_warning`]): a code that starts or ends a fold there is one this reader owes too.
    pub(crate) fn fold_from_snapshot(&mut self, warnings: &[Warned]) {
        self.fold_ends();
        for w in warnings {
            match w.code.as_str() {
                "compacting" => self.fold_begins(&w.detail),
                "compaction_pending" => self.fold_pending(&w.detail),
                "compacted"
                | "reseated"
                | "cleared"
                | "auto_compact_failed"
                | "compact_failed"
                | "summary_refused" => self.fold_ends(),
                _ => {}
            }
        }
    }

    /// What the model's step does to the screen: the one line the TUI draws as state is the
    /// waiting row; a limit line and a retry row are notes, and the arms that draw them read the
    /// model rather than a second copy of its rules.
    pub(crate) fn show_trouble(&mut self, step: &letibot_sessionlog::notice::Step) {
        use letibot_sessionlog::notice::{Line, Step};
        match step {
            Step::Stand(s) if s.line == Line::Waiting => {
                self.end_the_wait_row();
                let model = if s.model.is_empty() {
                    "the model server".to_string()
                } else {
                    s.model.clone()
                };
                self.waiting_provider = Some((model, s.at_ms));
            }
            Step::Lift(Line::Waiting) => self.waiting_provider = None,
            _ => {}
        }
    }

    /// A snapshot's warnings through the same model, in order, so a head that attached mid-outage
    /// draws the lines a head that watched it does. `turn_failed` is the ending that lifts the
    /// waiting row; the limit line is the head's own clock and stays as the snapshot found it.
    pub(crate) fn trouble_from_snapshot(&mut self, warnings: &[Warned]) {
        use letibot_sessionlog::notice::Line;
        self.trouble.clear_all();
        self.waiting_provider = None;
        for w in warnings {
            if w.code == "turn_failed" {
                if self.trouble.lift(Line::Waiting) {
                    self.show_trouble(&letibot_sessionlog::notice::Step::Lift(Line::Waiting));
                }
                continue;
            }
            let step = self.trouble.apply(
                &SessionEvent::Warning {
                    code: w.code.clone(),
                    detail: w.detail.clone(),
                    compaction: None,
                },
                w.ts,
            );
            self.show_trouble(&step);
        }
    }

    /// A warning the daemon raised. One family of
    /// [`App::event`]'s arms, moved here verbatim; `event` hands it only these variants.
    pub(crate) fn on_warning(&mut self, e: SessionEvent, ts: u64) -> Disposition {
        match e {
            SessionEvent::Warning {
                code,
                detail,
                compaction,
            } => {
                // The daemon publishes both this and `TurnFailed` on purpose - one is
                // state, one history - but on a screen they are one sentence twice.
                // Counted as filtered, not dropped: `filtered` says "chose not to show".
                if code == "turn_failed" || code == "self_door_down" {
                    return Disposition::Filtered;
                }
                // R737: the self-hosted door's wait is live state on the status row, not a note:
                // the row says what it waits for and how long, and the lift or the ending clears it.
                // The model has already set it; the sentence is not a note.
                if code == "self_door_waiting" {
                    return Disposition::Filtered;
                }
                // R711's seat wait is state on the status row as well as the note it was.
                if code == "model_seat_wait" {
                    self.seat_wait =
                        Some((detail.to_string(), if ts > 0 { ts } else { self.now_ms }));
                }
                if code == "model_seat_overrun" {
                    self.seat_wait = None;
                }
                // The lift of the wait: the model has already taken the row down; the sentence
                // falls through as the note it was.
                // The daemon's boot, as a state and not as rows - the line on the
                // tail and the label on a queued prompt; the steps are not the conversation.
                if self.boot_warning(&code, &detail) {
                    return Disposition::Filtered;
                }
                // The operator's run, which the daemon cannot read. No card is raised for it, so
                // the run's row keeps counting, the sentence is said where the person is looking,
                // and a bare line is held while the run lasts: it may be waiting on one.
                if code == "operator_run_unreadable" {
                    self.operator_unreadable(None);
                }
                // And the run whose rows could not be written: none are coming, so its row stops
                // counting here rather than running for the rest of the session.
                if code == "operator_shell_failed" {
                    self.operator_run = None;
                }
                // R542: the door is not there at all. R514's wait row claims the prompt is out and
                // the door is working on it; nothing listens at that address, so the row goes down
                // now rather than counting silence towards a deadline no answer will meet. Said per
                // attempt, so a retry's row is taken down by its own refusal.
                if code == "endpoint_refused" {
                    self.end_the_wait_row();
                }
                // And the run the daemon says is not there when a head asked to stop it: the head
                // drew it `interrupting…` from the key press, and that word has nothing to stand on
                // now. Its rows landed, or are landing; the warning row says what the daemon said.
                if code == "nothing_to_interrupt" {
                    self.operator_run = None;
                }
                // A state rather than a row: it must sit where the Responding text is
                // drawn, and it needs no clearing because only a restart ends it. The
                // daemon re-says it on every attach, so a late head gets it too.
                if code == "slash_refused" {
                    self.skill_load_refused(&detail);
                }
                if code == STORE_NEWER {
                    self.store_newer = Some(detail.to_string());
                    return Disposition::Filtered;
                }
                // Resolving at this warning, which precedes `compacted` and `reseated`, stops an
                // echo saying `queued` over a row the fork summarised away. An announcement or a
                // pending compaction is state drawn on the status row, not a conversation row.
                if code == "compaction_pending" {
                    self.fold_pending(&detail);
                    return Disposition::Filtered;
                }
                if code == "compacting" {
                    self.mark_fork();
                    self.fold_begins(&detail);
                    return Disposition::Filtered;
                }
                // An older daemon sends the same announcement under this code: mark the fork and
                // draw the note it always drew, so a head one version ahead still says what is
                // happening rather than nothing.
                if code == "auto_compact" {
                    self.mark_fork();
                }
                // `cleared` is the third fork's report (`/clear`), and the same resolution.
                if code == "compacted" || code == "reseated" || code == "cleared" {
                    self.reseat_at_compaction = false;
                    self.resolve_fork();
                    // The summary turn's spend: its endings never reached this head, so the meter
                    // adds it from the report, the way a turn's ending adds its own.
                    if let Some(c) = compaction.as_ref().and_then(|r| r.cost_micros_usd) {
                        self.spent_micros += c;
                        self.spent_seen = true;
                    }
                    // The record the fold made, for the view a click on the `written` counter
                    // opened: the daemon sends it split into the sections it asked for, so the view
                    // shows the record as it was folded rather than the last tail of it.
                    if code == "compacted" {
                        self.summary_folded(compaction.as_deref());
                    }
                    // The progress event is ephemeral - it carries no "done" - so the
                    // durable warning that the fork landed is what ends the walking line.
                    // A fold that failed ends it too, below: not a fold still running.
                    self.fold_ends();
                }
                if matches!(
                    code.as_str(),
                    "auto_compact_failed" | "compact_failed" | "summary_refused"
                ) {
                    // The turn stopped and said why. The view keeps the tail it had: *written where*
                    // after a failure is honestly answered by the last of it there was.
                    self.summary_failed(&detail);
                    self.fold_ends();
                }
                // The "N rows are being loaded" line is this head's own claim, and the daemon's refusal of the
                // open behind it is the one fact that ends it without rows. Held for the seating to say when a
                // seating follows (`load`), said here when the warning is the live arm's.
                if code == "resume_failed" || code == "open_failed" {
                    self.restore_refused(&detail, true);
                }
                // The reseat card (`app::reseat`): `prefix_stale` raises it and is still
                // filed as a note row for `/notes`; `prefix_current`/`reseated` take it
                // down on every head, and `reseat_refused` lets alt-r send again.
                if code == "prefix_stale" {
                    self.prefix_stale(detail.clone());
                }
                if code == "reseated" {
                    self.reseat_at_compaction = false;
                    self.prefix_current();
                }
                if code == "reseat_refused" {
                    self.reseat_at_compaction = false;
                    self.reseat_refused(&detail);
                }
                // The choice to wait for the fold is live state: the status row says so, and
                // the card comes down while the choice stands.
                if code == "reseat_at_compaction" {
                    self.reseat_at_compaction = true;
                    self.reseat = None;
                    return Disposition::Filtered;
                }
                // The clear is the card's signal and nothing else: the `reseated` row (or the
                // `compacted` one) already says in the record what moved the session, so a
                // second row saying the notice no longer applies is the same fact twice.
                if code == "prefix_current" {
                    self.reseat_at_compaction = false;
                    self.prefix_current();
                    return Disposition::Filtered;
                }
                // This warning is the live half of the channel, and `auto_compact_off` is
                // what the resident line and `/status` read. The settings row is the other
                // half, for a head that attaches later - see the `Settings` arm.
                if code == "auto_compact_no_progress" {
                    self.auto_compact_off = Some(format!("auto-compaction is off: {detail}"));
                }
                // The live half of `nags_paused`; the daemon's prose is not parsed. The
                // settings are asked for so the line names the pause's end in the
                // daemon's own words. A resume clears it outright.
                if code == "nags_paused" {
                    if self.nags_paused.is_none() {
                        self.nags_paused = Some(String::new());
                    }
                    self.queued.push(Action::Settings);
                }
                if code == "nags_resumed" {
                    self.nags_paused = None;
                }
                // Until the switch lands, "did my `/models` take?" needs an answer that
                // does not scroll away with the turn it is about, so it is a state. The
                // daemon's sentence is kept verbatim: it is the one that says when.
                if code == "model_switch_pending" {
                    self.model_pending = Some(detail.clone());
                    // Drawn on the status row rather than filed: a pending switch is
                    // something about to happen, and the applied/not-applied row that
                    // follows is the record.
                    return Disposition::Filtered;
                }
                if code == "model_switch_applied" || code == "model_switch_not_applied" {
                    self.model_pending = None;
                    if code == "model_switch_applied" {
                        self.reseat_at_compaction = false;
                    }
                    self.queued.push(Action::Settings);
                }
                // The model answering NOW, on the daemon's word rather than a request: the `model`
                // row moved on somebody else's act, and a name is state, not a finding to file.
                if code == letibot_sessionlog::protocol::MODEL_SET {
                    self.model_set(&detail, self.seq);
                    return Disposition::Filtered;
                }
                // A slash LISTING opens the pane whatever its length; `slash` and `slash_refused`
                // stay a note and an error row. The daemon types the reply by its verb.
                if code == "slash_listing" {
                    let (echo, body) = detail.split_once('\n').unwrap_or((&detail, ""));
                    let lines: Vec<String> = body.lines().map(without_control).collect();
                    self.slash_out = Some((echo.to_string(), lines));
                    self.push_surface(Surface::Listing);
                    return Disposition::Rendered;
                }
                // A refusal of a read the head made for a notice's second line is the
                // notice's answer, not the operator's business: the notice shows the
                // daemon's words. Matched by handle, else every pending notice ask.
                if code == "job_output_refused" {
                    use crate::ui::transcript::job_card::JobTail;
                    let pending: Vec<String> = self
                        .job_tails
                        .iter()
                        .filter(|(_, t)| matches!(t, JobTail::Asked))
                        .map(|(j, _)| j.clone())
                        .collect();
                    let pane_reading = self
                        .job_out
                        .as_ref()
                        .is_some_and(|v| v.loading || v.polling);
                    let named: Vec<String> = pending
                        .iter()
                        .filter(|j| detail.contains(&format!("`{j}`")))
                        .cloned()
                        .collect();
                    let theirs = if !named.is_empty() {
                        named
                    } else if !pane_reading {
                        pending
                    } else {
                        Vec::new()
                    };
                    let pane_named = self
                        .job_out
                        .as_ref()
                        .is_some_and(|v| (v.loading || v.polling) && theirs.contains(&v.job));
                    if !theirs.is_empty() && !pane_named {
                        for j in theirs {
                            self.job_tail_landed(&j, JobTail::Gone(detail.clone()));
                        }
                        return Disposition::Filtered;
                    }
                }
                // Answered in the pane that asked, which is still open: left alone it
                // would sit at `reading...` for ever, waiting for a window that is not
                // coming. The conversation gets the note as well.
                if code == "job_output_refused"
                    && let Some(v) = self.job_out.as_mut()
                {
                    v.loading = false;
                    v.polling = false;
                    v.error = Some(detail.clone());
                }
                // Every warning's sentence goes where `warning::Go` says, never into the
                // conversation. A code that lands here unclassified goes to `/notes` and draws
                // nothing.
                match letibot_sessionlog::warning::destination(&code) {
                    // A slash reply leads with the typed line; the answer is what is said.
                    letibot_sessionlog::warning::Go::Status => match detail.split_once('\n') {
                        Some((echo, answer))
                            if echo.starts_with('/') && code.starts_with("slash") =>
                        {
                            self.say(&answer.replace('\n', " · "))
                        }
                        _ => self.say(&detail),
                    },
                    letibot_sessionlog::warning::Go::Model => {}
                    letibot_sessionlog::warning::Go::Notes => self.count_fault(&code),
                }
                // The weather counter (`warning::ALARM_ONLY`) is a second count over the same
                // rule: one code, one counter, and a code that names the edge and has none says so.
                if letibot_sessionlog::warning::to_the_alarm(&code) && !self.count_edge_note(&code)
                {
                    self.note_beside(Note::Warned(Warned {
                        code: "alarm_only_unregistered".into(),
                        detail: format!(
                            "`{code}` is classified as edge-bound and this head has no counter \
                             for it, so nothing on the edge points at the sentence `/notes` now \
                             lists. See `warning::ALARM_ONLY`."
                        ),
                        ts,
                    }));
                }
                self.note_beside(Note::Warned(Warned { code, detail, ts }));
                Disposition::Filtered
            }
            _ => unreachable!("on_warning was handed an event it does not handle"),
        }
    }

    /// The daemon refused the open behind a restore this head is promised rows by: the restore row's
    /// claim ("N rows not loaded yet") is false from here, and its bar ends. The sentence is the answer
    /// to a pick this head may have made, so it is said where the pick was answered - at once on the
    /// live arm, and by the seating on the snapshot arm ([`App::open_refused`]), never filed away as
    /// history while the rows are still the thing waited for. A session whose rows arrived, or one the
    /// store never promised rows, keeps the warning's ordinary routing.
    pub(crate) fn restore_refused(&mut self, detail: &str, live: bool) {
        if self
            .filling
            .as_ref()
            .is_some_and(|(what, ..)| what == letibot_sessionlog::RESTORING_ROWS)
        {
            self.filling = None;
        }
        // The daemon says this twice - `resume_failed` with the error, then `open_failed` with the
        // sentence - so the later one replaces the earlier where the earlier is still being said.
        let earlier = self.open_refused.take();
        let promised = self.restoring.take().is_some();
        // Neither: the rows arrived, or the store never promised any - the warning is history.
        if !(promised || earlier.is_some()) {
            return;
        }
        self.open_refused = Some(detail.to_string());
        if live && (promised || earlier.as_deref() == self.notice.as_deref()) {
            self.say(detail);
        }
    }

    /// A provider in trouble, in the one place it belongs: a rate limit, a timeout and a stall are
    /// the LIVE line's business (the ladder is handling them, and [`App::on_model_retry`] draws it),
    /// so they file no row here; a spent account and a move are the two that do.
    pub(crate) fn on_provider_trouble(&mut self, e: SessionEvent, ts: u64) -> Disposition {
        let SessionEvent::ProviderTrouble {
            kind,
            model,
            detail,
            reset_ms,
            count,
            switched_to,
        } = e
        else {
            unreachable!("on_provider_trouble was handed an event it does not handle")
        };
        // A move the daemon made is said by `model_fallback`, with the refusal that caused it and
        // where the session went: this event's `switched_to` is the same fact as a type, and a
        // second row for it would be the two-rows-for-one-event defect this head keeps deleting.
        if switched_to.is_some() || kind != "quota" {
            return Disposition::Filtered;
        }
        // The account cannot pay: a Failure the model never got, so it is filed beside the
        // conversation and counted on the edge, as every `Go::Notes` failure is.
        let code = "provider_quota";
        let detail = letibot_sessionlog::warning::quota_sentence(&model, &detail, reset_ms, count);
        self.count_fault(code);
        self.note_beside(Note::Warned(Warned {
            code: code.into(),
            detail,
            ts,
        }));
        Disposition::Filtered
    }

    /// A fault is never only a list nobody opened: the edge counts it, and `/status` holds the
    /// number. A routine note asks the reader nothing and is listed alone.
    fn count_fault(&mut self, code: &str) {
        let class = letibot_sessionlog::warning::class(code);
        if class.is_refused() {
            self.refused += 1;
        } else if class.is_failure() {
            self.failed += 1;
        }
    }

    /// The model not answering, as one live line rewritten on each attempt. A count that goes down
    /// is a second outage. `gone` removes the line: a recovered retry is not a finding.
    pub(crate) fn on_model_retry(&mut self, e: SessionEvent, ts: u64) -> Disposition {
        let SessionEvent::ModelRetry {
            host,
            attempts,
            said,
            log,
            ended,
            gone,
            next_ms,
        } = e
        else {
            unreachable!("on_model_retry was handed an event it does not handle")
        };
        let live = self.notes.iter().position(
            |(_, n)| matches!(n, Note::Retrying(r) if r.live() && r.attempts <= attempts),
        );
        if gone {
            if let Some(i) = live {
                self.drop_note(i);
            }
            return Disposition::Rendered;
        }
        // The send failed: its wait for a first byte is over, whatever the row said. A self door's
        // wait and a seat wait are other waits and stay.
        self.first_byte = None;
        self.door_queue = None;
        match live {
            None => {
                self.file_retry(host, attempts, said, log, ended, ts);
                if let Some((_, Note::Retrying(r))) = self.notes.last_mut() {
                    r.next_ms = next_ms;
                }
            }
            Some(i) => {
                let seam = match self.notes[i].0 {
                    Placed::Seam(at) => at,
                    Placed::Before | Placed::Beside => 0,
                };
                if let (_, Note::Retrying(r)) = &mut self.notes[i] {
                    r.host = host;
                    r.attempts = attempts;
                    r.said = said;
                    r.log = log;
                    r.ended = ended;
                    r.moved_ms = ts;
                    r.next_ms = next_ms;
                }
                // The row is a seam the walk has already passed and the walk is incremental, so the
                // one honest way to move a drawn row is to make it draw again from the row before.
                self.invalidate_history_from(seam.saturating_sub(1));
            }
        }
        Disposition::Rendered
    }

    /// The row a series opens with, filed where the conversation is now.
    fn file_retry(
        &mut self,
        host: String,
        attempts: u32,
        said: String,
        log: Vec<String>,
        ended: Option<String>,
        ts: u64,
    ) {
        self.retry_series += 1;
        self.file_note(Note::Retrying(Retry {
            series: self.retry_series,
            host,
            attempts,
            said,
            log,
            ended,
            ts,
            moved_ms: ts,
            next_ms: None,
        }));
    }
}
