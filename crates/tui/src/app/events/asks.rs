//! Events that ask the person something, and their answers: a decision, a secret, a prompt,
//! an explanation, a denial.

use super::*;
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::view::{OpenDecision, SettledDecision, Warned};

impl App {
    /// A question the operator was answering as the daemon stopped holding it. The words typed in the card's
    /// reply box were an answer, not a prompt, and the card they belonged to is gone: they are dropped, said and not
    /// silent. A permission's words go with it too - the box is the card's, whoever typed into it - and nothing in
    /// the composer is ever touched (R688).
    pub(crate) fn drop_a_gone_questions_draft(
        &mut self,
        was_asking: Option<OpenDecision>,
        same_session: bool,
    ) {
        let Some(d) = was_asking else {
            return;
        };
        // A switch is not a card going away: the question is the outgoing session's, and its box
        // is emptied with the rest of that session's state, silently.
        if !same_session || d.req_id.starts_with(crate::app::todos::TODO_ASK) {
            return;
        }
        // Only the words that were THIS card's: the box belongs to the front card, and a card still
        // open, put away or being answered is one whose words are still its own.
        if self.card_field.text().is_empty()
            || self.open.first().is_some_and(|o| o.req_id == d.req_id)
            || self.away.iter().any(|a| a.decision.req_id == d.req_id)
            || self.answering.iter().any(|a| a.decision.req_id == d.req_id)
        {
            return;
        }
        self.card_field = letibot_ui::editor::Editor::new();
        self.say("that card is no longer open — what you typed in its reply box was cleared");
    }

    /// The daemon cannot read the operator's run, so it cannot say whether it waits on a line. No
    /// card for that: a card owns every key, and one held this head for a whole two-minute `! sudo`.
    /// The run's row keeps counting and a bare line is held while it lasts ([`App::submit`]).
    pub(crate) fn operator_unreadable(&mut self, command: Option<&str>) {
        let named = command
            .map(str::to_string)
            .or_else(|| self.operator_run.as_ref().map(|r| r.line.clone()))
            .unwrap_or_else(|| "your command".to_string());
        // The run is matched by its command when the daemon named one this head holds.
        if let Some(run) = self.operator_run.as_mut()
            && command
                .is_none_or(|c| letibot_sessionlog::operator_shell_command(&run.line) == Some(c))
        {
            run.unreadable = true;
        }
        self.say(&format!(
            "{named} is running and this daemon cannot read it — if it is waiting on a line, \
             `!send LINE` answers it"
        ));
    }

    /// Asks and their answers: decisions, secrets, prompts, explanations, denials. One family of
    /// [`App::event`]'s arms, moved here verbatim; `event` hands it only these variants.
    pub(crate) fn on_ask_event(&mut self, e: SessionEvent, ts: u64) -> Disposition {
        match e {
            SessionEvent::DecisionRequested {
                req_id,
                kind,
                call_id,
                access,
                summary,
                target,
                write_targets,
                edits,
                detail,
                options,
                options_note,
                choices,
                because,
                advice,
                shadow,
                deadline,
                on_timeout,
                subagent,
                ..
            } => {
                // An answer is already on its way, and this say is a replay or a resync: putting
                // the card back would let the next Enter send the same answer a second time.
                if self.answering.iter().any(|a| a.decision.req_id == req_id) {
                    return Disposition::Rendered;
                }
                // A card the operator put away stays away when its question is said again
                // (a replay, a second head's resync): refreshed in place, still not on screen.
                if let Some(a) = self.away.iter_mut().find(|a| a.decision.req_id == req_id) {
                    a.decision = OpenDecision {
                        req_id,
                        write_targets,
                        kind,
                        call_id,
                        access,
                        summary,
                        target,
                        detail,
                        options,
                        options_note,
                        choices,
                        because,
                        advice,
                        shadow,
                        deadline,
                        on_timeout,
                        subagent,
                        asked_ts: a.decision.asked_ts,
                        edits,
                    };
                    return Disposition::Rendered;
                }
                // The highlight is NOT reset here: the card goes to the BACK, and the one on
                // screen keeps the row the operator moved to. `App::sync_front` resets it when
                // the front card changes, so a fresh question still starts at the top.
                let d = OpenDecision {
                    req_id,
                    write_targets,
                    kind,
                    call_id,
                    access,
                    summary,
                    target,
                    detail,
                    options,
                    options_note,
                    choices,
                    because,
                    advice,
                    shadow,
                    deadline,
                    on_timeout,
                    subagent,
                    // The envelope's clock, which is the stamp the view gives a snapshot's card:
                    // the status row counts the wait on the operator from it.
                    asked_ts: ts,
                    edits,
                };
                // Another seat's board question waits on the seat-questions line and never takes
                // the keyboard; one the operator opened is refreshed where it is.
                let board = crate::ui::cards::decision::is_board_ask(&d.req_id);
                if board && !self.open.iter().any(|o| o.req_id == d.req_id) {
                    self.park_board_ask(d);
                    return Disposition::Rendered;
                }
                match self.open.iter().position(|o| o.req_id == d.req_id) {
                    Some(i) if board => {
                        self.open[i] = d;
                    }
                    _ => {
                        let new = !self.open.iter().any(|o| o.req_id == d.req_id);
                        self.open.retain(|o| o.req_id != d.req_id);
                        self.open.push(d);
                        // A card is answered with its turn in view: a held place in the scrollback
                        // drew it under rows from an earlier answer.
                        if new && !self.following() {
                            self.scroll = 0;
                            self.anchor = None;
                        }
                    }
                }
                Disposition::Rendered
            }
            SessionEvent::DecisionAnswered {
                req_id,
                outcome,
                by,
                basis,
                late,
            } => {
                // A question put away and settled while away - its deadline lapsed, another
                // head answered it - settles exactly as an open one does, and its kept draft
                // goes with it: there is nothing left to answer.
                if let Some(i) = self.away.iter().position(|a| a.decision.req_id == req_id) {
                    let a = self.away.remove(i);
                    self.open.push(a.decision);
                }
                // …and one this head answered, closed when the answer left: it settles
                // here like an open one, read off the same card.
                let mut answered_here = false;
                if let Some(i) = self
                    .answering
                    .iter()
                    .position(|a| a.decision.req_id == req_id)
                {
                    let a = self.answering.remove(i);
                    self.open.push(a.decision);
                    answered_here = true;
                }
                // Read off the open decision BEFORE it is removed: the answer event carries
                // only the `req_id`, and the oracle's `advice` can never ride it - its `basis`
                // is the DECIDER's. `kind` too: a question's ending travels as `Cancelled`.
                let (summary, call_id, kind, advice, asker) = self
                    .open
                    .iter()
                    .find(|d| d.req_id == req_id)
                    .map(|d| {
                        (
                            d.summary.clone(),
                            d.call_id.clone(),
                            d.kind.clone(),
                            d.advice.clone(),
                            // Whose call it was, when it was not this session's: a subagent's card
                            // is raised where the head is, and its call id may be one of this
                            // round's - the id alone would put the child's approval on the
                            // parent's row.
                            d.subagent.as_ref().map(|s| s.handle.clone()),
                        )
                    })
                    .unwrap_or_default();
                let own_call = asker.as_deref().is_none_or(|who| who == self.session_id);
                // The front card, before the settlement takes it: the words in its reply box are
                // that card's answer, and only a question on screen owns them.
                let was_asking = self.open.first().cloned();
                self.open.retain(|d| d.req_id != req_id);
                // A card this head answered has already spent its box's words. Only a question that
                // closed under the operator's fingers leaves words that were an answer, not a prompt.
                if !answered_here {
                    self.drop_a_gone_questions_draft(was_asking, true);
                }
                let d = SettledDecision {
                    req_id,
                    kind: kind.clone(),
                    call_id: call_id.clone(),
                    session: asker.filter(|_| !own_call),
                    summary,
                    outcome,
                    by,
                    basis,
                    advice,
                    late,
                };
                // A permission settles on the call it gated, so it rides that call's card in
                // the dim register. A question has no call to ride and stays a note - as does
                // a log recorded before the field existed - and so does another session's call,
                // whose id says nothing about this round's rows.
                if let Some(call_id) = &call_id
                    && own_call
                    && let Some(t) = self.turn.as_mut()
                    && let Some(c) = t.calls.iter_mut().find(|c| &c.call_id == call_id)
                {
                    c.decision = Some(d);
                } else {
                    // No call to ride, so there is no model row for this decision to be the
                    // second version of: it is filed beside like every other operator-side fact.
                    self.note_beside(Note::settled(d));
                }
                Disposition::Rendered
            }
            SessionEvent::SecretRequested {
                req_id,
                prompt,
                command,
                deadline,
                for_what,
                key,
                keep_ms,
                host,
                waiting,
            } => {
                if command.is_empty() {
                    self.key_secrets.push(req_id.clone());
                }
                // A second ask for the same key joins the card that is already up: the same
                // req_id, so the person's typing survives, and one more on the count so they
                // know one answer covers both.
                let mut typing = self.secret_buf.clone();
                if self.secret.as_ref().is_some_and(|s| s.req_id != req_id) {
                    typing.clear();
                }
                self.secret = Some(SecretAsk {
                    req_id,
                    prompt,
                    command,
                    deadline,
                    for_what,
                    key,
                    keep_ms,
                    host,
                    waiting: waiting.max(1),
                });
                self.secret_buf = typing;
                Disposition::Rendered
            }
            SessionEvent::SecretSettled { req_id, given, by } => {
                // A key card is a secret request with no command (`Harness::obtain_key`),
                // remembered by id because the card itself may already be gone.
                let was_key = match self.key_secrets.iter().position(|r| *r == req_id) {
                    Some(i) => {
                        self.key_secrets.remove(i);
                        true
                    }
                    None => false,
                };
                if self.secret.as_ref().is_some_and(|s| s.req_id == req_id) {
                    self.secret = None;
                    self.secret_buf.clear();
                }
                if was_key {
                    // Given: the daemon says where it was saved (`provider_key_saved`), so
                    // one line rather than two. Not given: the refusal is the operator's.
                    if !given {
                        self.say(&format!("no key given ({by})"));
                        self.note_beside(Note::Warned(Warned {
                            code: "provider_key_refused".into(),
                            detail: format!("no key given ({by})"),
                            ts,
                        }));
                    }
                    return Disposition::Rendered;
                }
                self.say(&if given {
                    format!("password given by {by}")
                } else {
                    format!("no password given ({by})")
                });
                self.note_beside(Note::Warned(Warned {
                    code: "sudo".into(),
                    detail: if given {
                        format!("password given by {by}")
                    } else {
                        format!("no password given ({by})")
                    },
                    ts,
                }));
                Disposition::Rendered
            }
            // A command of the operator's own is waiting for an answer: the card is up for as
            // long as the run is blocked and owns the keyboard while it is. Its text is NOT
            // masked - this is a line for a program's stdin; a password has its own card.
            SessionEvent::PromptRequested {
                req_id,
                job,
                command,
                question,
                reading,
            } => {
                // A card raised on NO reading is no question. A daemon older than this head still
                // sends one for a run it cannot read, and it owned every key for as long as the run
                // lasted: the sentence is said instead, and the keys stay the operator's.
                if reading == letibot_sessionlog::PromptReading::Unreadable {
                    // The run is matched by its command when the daemon named one this head holds.
                    self.operator_unreadable(Some(&command));
                    return Disposition::Rendered;
                }
                // A question from a RUNNING PROGRAM outranks the question about killing one:
                // a prompt can arrive while the confirmation stands, and then `y` would be both
                // this card's yes and that card's text. The confirmation yields, and says so.
                if let Some(ask) = self.term_ask.take() {
                    self.say(&format!(
                        "{} is still running — your command's question came first, so nothing \
                         was ended. `!term close` asks again.",
                        ask.line
                    ));
                }
                self.prompt = Some(PromptAsk {
                    req_id,
                    job,
                    command,
                    question,
                });
                self.prompt_buf.clear();
                // A card that arrives takes the screen, even with the last one put away: a head
                // that kept its own "put away" across it would swallow the second question `apt`
                // asks.
                self.prompt_away = false;
                Disposition::Rendered
            }
            // The card comes down, whether it was answered or the command ended - and the
            // sentence says which, because those are different things to have happened to a
            // person who was about to type.
            SessionEvent::PromptSettled { req_id, sent, by } => {
                if self.prompt.as_ref().is_some_and(|p| p.req_id == req_id) {
                    self.prompt = None;
                    self.prompt_buf.clear();
                    self.prompt_away = false;
                }
                self.say(&if sent {
                    format!("answer sent by {by}")
                } else {
                    format!("nothing sent ({by})")
                });
                self.note_beside(Note::Warned(Warned {
                    code: "prompt".into(),
                    detail: if sent {
                        format!("answer sent by {by}")
                    } else {
                        format!("nothing sent ({by})")
                    },
                    ts,
                }));
                Disposition::Rendered
            }
            // The daemon started the operator's own `!` command: the echo leaves the queue here and is
            // drawn `running` until its rows land, which for a long command is minutes after it said
            // `queued`. A line this head has no echo for is another head's, and that head draws it.
            SessionEvent::OperatorShellStarted { job, command } => {
                // The echo's FIRST line is the `!` line: a prompt typed behind it mid-turn joins the
                // same entry, and that remainder stays queued for its own row.
                let echo = self.pending_prompts.iter().position(|p| {
                    p.split('\n')
                        .next()
                        .and_then(letibot_sessionlog::operator_shell_command)
                        == Some(command.as_str())
                });
                match echo {
                    Some(at) => {
                        let entry = self.pending_prompts.remove(at);
                        self.after_turn.retain(|p| *p != entry);
                        self.unconfirmed.retain(|p| *p != entry);
                        let mut lines = entry.splitn(2, '\n');
                        let line = lines.next().unwrap_or("").to_string();
                        if let Some(rest) = lines.next() {
                            self.pending_prompts.insert(at, rest.to_string());
                        }
                        self.operator_run = Some(OperatorRun {
                            line,
                            job,
                            started_at: self.now_ms,
                            unreadable: false,
                            interrupting: None,
                            moving: None,
                        });
                        Disposition::Rendered
                    }
                    None => Disposition::Filtered,
                }
            }
            // The plan is a document; the transcript is not where it goes.
            SessionEvent::Explain { .. } => Disposition::Filtered,
            // Always rendered, at every verbosity: a denial the operator cannot see
            // manufactures the workaround, so it goes into the transcript beside the call it
            // refused. It reuses `Note::Warned`; `code` carries what a reader needs.
            SessionEvent::DenialRaised {
                request_id,
                tool,
                summary,
                by,
                basis,
                outcome,
                repeat_count,
                breaker_open,
                grant,
                ..
            } => {
                let repeat = if breaker_open {
                    format!(
                        " · breaker OPEN after {repeat_count} consecutive refusals; only you \
                         can lift it"
                    )
                } else if repeat_count > 1 {
                    format!(" · attempt {repeat_count} at the same task direction")
                } else {
                    String::new()
                };
                // A refusal the harness made is not a question for the operator: nobody was
                // asked, no grant lifts it, and the tool's own result row one above already
                // explains it. A refusal somebody DECIDED keeps the loud register.
                if by.starts_with("boundary:") {
                    // Only when it has something the row does not: on a single refusal this
                    // note would say the row's own words twice. What the row cannot say is that
                    // this is a repeat, or that the breaker has closed the direction.
                    if !repeat.is_empty() {
                        self.note_beside(Note::NotRun(Warned {
                            code: format!("denied:{request_id}"),
                            // The gist, not the transcript of it: layer A's
                            // explanation runs to a paragraph per unresolved
                            // construct and every word of it is for the model.
                            detail: format!(
                                "{tool} {outcome} — {}{repeat}",
                                first_sentence(&basis)
                            ),
                            ts,
                        }));
                    }
                } else {
                    self.note_beside(Note::Warned(Warned {
                        code: format!("denied:{request_id}"),
                        detail: format!(
                            "REFUSED {tool} — {summary}. {outcome} by {by}: {basis}{repeat}. {grant}"
                        ),
                        ts,
                    }));
                }
                Disposition::Rendered
            }
            _ => unreachable!("on_ask_event was handed an event it does not handle"),
        }
    }
}
