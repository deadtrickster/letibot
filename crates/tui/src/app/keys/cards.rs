//! Keys a card owns: while a card is up - a confirmation, a draft, a secret, an ask, a decision's
//! ladder, the quit card, a setting's values - its keys are its own.

use super::*;
use std::ops::ControlFlow;

/// How long after the `allow-all` card appears its answer keys take nothing. A card a frame
/// opens sits under keys already on their way, and the arming window is the guard that catches
/// them: the hold and the composer guard cannot, being read only after a key has landed.
pub(crate) const MODE_ARM_MS: u64 = 500;

/// How long a `/login chat <code>` card ignores every key: it opens from the Enter that
/// submitted the line, and a second key in that read is not an answer (R681).
pub(crate) const LINK_ARM_MS: u64 = 300;

impl App {
    /// The `allow-all` confirmation owns the keyboard, as the password field does: a question this
    /// consequential must not be answered by a key aimed at the composer. Only `y`/`Y` confirms
    /// (R681), everything else is a no, and the pointer answers nothing - a wheel scrolls on.
    pub(crate) fn key_mode_confirm(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if self.mode_confirm.is_some() {
            match k {
                Key::WheelUp | Key::WheelDown => return ControlFlow::Continue(()),
                Key::Click { .. } => return ControlFlow::Break(None),
                _ => {}
            }
            // The card opens asynchronously, from another head's frame, so a key on its heels
            // can be the keystroke that sent the line the operator was typing. Words in the
            // composer hold it back, and so does the card's first moments (MODE_ARM_MS). Enter
            // is held here too, though it no longer confirms: a stray Enter must not cancel.
            if matches!(k, Key::Enter | Key::Char('y') | Key::Char('Y')) {
                if !self.editor.text().is_empty() {
                    self.say(
                        "the composer has words in it — clear them (ctrl-c) to answer, or esc puts \
                         the card away",
                    );
                    return ControlFlow::Break(None);
                }
                if self.now_ms.saturating_sub(self.mode_confirm_at) < MODE_ARM_MS {
                    self.say("the card just came up — press y again to answer it");
                    return ControlFlow::Break(None);
                }
            }
            // The card's first moments and the composer guard above hold the answer keys
            // back; every other key a person might be typing steps the card aside rather than
            // answering it, because a key aimed at the composer must settle nothing.
            if matches!(k, Key::Esc)
                || !matches!(
                    k,
                    Key::Char('y') | Key::Char('Y') | Key::Char('n') | Key::Char('N')
                )
            {
                let asked = self.mode_asked.take();
                self.mode_confirm = None;
                if let Some(asked) = asked {
                    // Put away, not refused: the daemon's request stays open and alt-a brings
                    // the card back, so a stray key sends nothing on the asker's behalf.
                    self.mode_away = Some(asked);
                    self.say(
                        "allow-all put away — the request keeps waiting · alt-a brings the card back",
                    );
                } else {
                    self.say("allow-all cancelled — the mode did not change");
                }
                self.bring_next_mode_card();
                return ControlFlow::Break(None);
            }
            let name = self.mode_confirm.take().unwrap();
            // Which card this was decides which frame goes out: the operator's own `/mode allow-all`
            // is a point THEY asked for and goes as `Mode { consented }`, while a card another head
            // asked for is answered by its id, so the daemon settles only the request shown.
            let asked = self.mode_asked.take();
            let yes = matches!(k, Key::Char('y') | Key::Char('Y'));
            let out = match (asked, yes) {
                (Some(asked), yes) => {
                    self.say(if yes {
                        "allow-all confirmed for this session"
                    } else {
                        "allow-all cancelled — the mode did not change"
                    });
                    Some(Action::ModeConsent {
                        req_id: asked.req_id,
                        yes,
                    })
                }
                (None, true) => {
                    self.say("allow-all confirmed for this session");
                    Some(Action::Mode {
                        name,
                        consented: true,
                    })
                }
                (None, false) => {
                    self.say("allow-all cancelled — the mode did not change");
                    None
                }
            };
            // A confirmation waiting behind this one takes the slot now: the queue exists so
            // the front card is never silently replaced, and the drain is what keeps it moving.
            self.bring_next_mode_card();
            return ControlFlow::Break(out);
        }
        ControlFlow::Continue(())
    }

    /// The new-todo card owns the keyboard, ahead of the composer and behind nothing else that is
    /// modal. Three keys are its own; everything else is the composer's, so the title and the
    /// description are typed, edited and pasted with the keys the operator already has.
    pub(crate) fn key_todo_draft(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if self.todo_draft.is_some() {
            match k {
                Key::Tab => {
                    let live = self.input().to_string();
                    let mut shown = String::new();
                    if let Some(draft) = self.todo_draft.as_mut() {
                        // The composer's text goes into the field being LEFT and the field entered
                        // comes out. It is read BEFORE the focus moves: `shown` answers for the focused
                        // field, so asking after the move would answer with the one just left.
                        draft.take(&live);
                        let next = draft.next();
                        shown = draft.shown("", next);
                        draft.focus = next;
                    }
                    self.set_composer(&shown);
                    return ControlFlow::Break(None);
                }
                Key::Enter => {
                    let live = self.input().to_string();
                    let Some(mut draft) = self.todo_draft.take() else {
                        return ControlFlow::Break(None);
                    };
                    draft.take(&live);
                    // A title is required and the card stays up without one - the only field
                    // rule, and saying so beats storing a row of nothing.
                    if draft.title.trim().is_empty() {
                        self.todo_draft = Some(draft);
                        self.say("a todo item needs a title — type one, or esc to cancel");
                        return ControlFlow::Break(None);
                    }
                    let mut text = draft.title.trim().to_string();
                    if !draft.detail.trim().is_empty() {
                        text.push_str(" — ");
                        text.push_str(draft.detail.trim());
                    }
                    // The row byte cap, with the card still up: the rule `/todo TEXT` and `todo_write`
                    // keep, asked of the COMPOSED row so both doors measure one string. A row is
                    // stored as written; only this bound is refused.
                    if let Some(why) = row_refusal(&text) {
                        self.todo_draft = Some(draft);
                        self.say(&why);
                        return ControlFlow::Break(None);
                    }
                    let when = if draft.when.trim().is_empty() {
                        None
                    } else {
                        Some(letibot_sessionlog::event::TodoCondition::Job {
                            handle: draft.when.trim().to_string(),
                        })
                    };
                    self.set_composer("");
                    // The row is filed HERE, not by handing the card's words to the verb parser: a
                    // title reading `done 2` would be taken for the verb and move a row the reader
                    // never named. A form's fields are fields; the verbs stay the typed door.
                    let mut mine = self.operator_todos();
                    mine.push(letibot_sessionlog::event::TodoEntry {
                        content: text,
                        status: letibot_sessionlog::event::TodoStatus::Pending,
                        by: letibot_sessionlog::event::TodoBy::Operator,
                        when,
                        // A row filed here waits on nothing: the card's three fields are the
                        // title, the detail and a JOB handle, and an edge is not one of them -
                        // `todo_write` is where a row learns to wait on another.
                        needs: Vec::new(),
                    });
                    self.echo_operator_todos(mine.clone());
                    return ControlFlow::Break(Some(Action::SetOperatorTodos {
                        items: mine,
                        moved: Vec::new(),
                    }));
                }
                Key::Esc | Key::CtrlC => {
                    self.todo_draft = None;
                    self.set_composer("");
                    // The card's cancel, in the words every other setup card's cancel uses: what
                    // was NOT done, so a card that goes can be told from one that took.
                    self.say("cancelled — no todo row was added");
                    return ControlFlow::Break(None);
                }
                _ => {}
            }
        }
        ControlFlow::Continue(())
    }

    /// A password field owns the keyboard: while a command is waiting, characters and pastes go
    /// into the buffer, Enter sends it, and Esc and Ctrl+C both refuse it - the same frame, because
    /// both are the operator declining, and a card that only looks refused leaves the program
    /// waiting out its deadline for a password nobody is going to type. Esc on the operator's own
    /// `!` run, while that run is in flight and the daemon can take the stop, stops the run
    /// instead, the way it would with no card up, and the daemon settles the card with the run.
    /// Nothing reaches the composer, the ladder or the scrollback while the card is up, so a
    /// password cannot land in a prompt; when it comes down, the composer takes keys and echo back.
    pub(crate) fn key_secret(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if let Some(ask) = &self.secret {
            let req_id = ask.req_id.clone();
            let keep = ask.keep_ms;
            // A key ask has no command: the card says "an API key is needed" and the sentence
            // names a key rather than a program, or it reads as a refusal of a command that ran.
            let keyless = ask.command.is_empty();
            // What the refusal sentence names as the thing that asked. Off the command, because
            // the field is every program's ask and not `sudo`'s.
            let who = crate::ui::cards::asks::asker_name(&ask.command);
            // `! sudo …` waiting on its password: the run is in flight, the card names its command,
            // and the daemon speaks the frame that stops it.
            let the_run = self.operator_run_stoppable()
                && self
                    .operator_run
                    .as_ref()
                    .is_some_and(|run| run.command() == ask.command);
            match k {
                Key::Char(c) => self.secret_buf.push(*c),
                Key::Paste(s) => self.secret_buf.push_str(s.trim_end_matches(['\n', '\r'])),
                Key::Backspace => {
                    self.secret_buf.pop();
                }
                Key::KillToStart | Key::KillToEnd => self.secret_buf.clear(),
                Key::Enter | Key::AltK => {
                    // Two answers, and the card prints both when it offers a window: Enter is
                    // "this command only", which is the default because it is the one that
                    // leaves nothing behind. alt-k keeps the value for the window the asker
                    // allowed, and only an ask with a key can offer one at all.
                    let keeping = match k {
                        Key::AltK => keep,
                        _ => None,
                    };
                    if matches!(k, Key::AltK) && keeping.is_none() {
                        // No name to file it under: the card says so rather than swallowing the
                        // key and looking broken.
                        self.say("this ask cannot be kept — enter sends it for this command only");
                        return ControlFlow::Break(None);
                    }
                    let secret = std::mem::take(&mut self.secret_buf);
                    self.secret = None;
                    return ControlFlow::Break(Some(Action::Secret {
                        req_id,
                        secret: Some(secret),
                        keep_ms: keeping,
                    }));
                }
                // The run's own stop, with the card: the password is moot once the program asking
                // for it is being ended, so the card comes down on this frame and the daemon
                // settles it on every head.
                Key::Esc if the_run => {
                    self.secret_buf.clear();
                    self.secret = None;
                    return ControlFlow::Break(self.esc_on_operator_run());
                }
                Key::Esc => {
                    // The refusal, on ctrl-c's frame. This arm used to put the card away and send
                    // nothing: the ask stayed open at the daemon, and the composer, still masked,
                    // drew nothing the operator typed after it - a prompt that read as dead until
                    // the head was restarted.
                    self.secret_buf.clear();
                    self.secret = None;
                    self.say(&if keyless {
                        "no key given - the ask was refused".to_string()
                    } else {
                        format!("no password given - {who} was refused")
                    });
                    return ControlFlow::Break(Some(Action::Secret {
                        req_id,
                        secret: None,
                        keep_ms: None,
                    }));
                }
                Key::CtrlC => {
                    self.secret_buf.clear();
                    self.secret = None;
                    return ControlFlow::Break(Some(Action::Secret {
                        req_id,
                        secret: None,
                        keep_ms: None,
                    }));
                }
                _ => {}
            }
            return ControlFlow::Break(None);
        }
        ControlFlow::Continue(())
    }

    /// `/login chat <code>`, waiting for the operator: `y`/`Y` sends the code to the daemon to
    /// link the account, `n` declines so LibreChat hears so at once, and anything else - Enter
    /// and Esc included - puts the card away with nothing linked. Every key in the submitting
    /// read and the card's first moments are ignored (R681).
    pub(crate) fn key_link_ask(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if let Some(ask) = self.link_ask.take() {
            match k {
                Key::WheelUp | Key::WheelDown => {
                    self.link_ask = Some(ask);
                    return ControlFlow::Continue(());
                }
                Key::Click { .. } => {
                    self.link_ask = Some(ask);
                    return ControlFlow::Break(None);
                }
                _ => {}
            }
            // The card opens from the Enter that submitted `/login chat CODE`, so a key in that
            // read (or on its heels) is ignored rather than answering or dismissing it.
            if self.now_ms.saturating_sub(self.link_ask_at) < LINK_ARM_MS {
                self.link_ask = Some(ask);
                return ControlFlow::Break(None);
            }
            return ControlFlow::Break(match k {
                Key::Char('y') | Key::Char('Y') => {
                    self.say(&format!(
                        "linking LibreChat account {} to the head API…",
                        ask.code
                    ));
                    Some(Action::Slash {
                        line: format!("login chat {}", ask.code),
                    })
                }
                Key::Char('n') | Key::Char('N') => {
                    self.say(&format!(
                        "declined pairing code {} — nothing was linked",
                        ask.code
                    ));
                    Some(Action::Slash {
                        line: format!("login chat deny {}", ask.code),
                    })
                }
                _ => {
                    self.say("link cancelled — nothing was linked");
                    None
                }
            });
        }
        ControlFlow::Continue(())
    }

    /// The confirmation that ends a pane owns the keys while it is up, checked ahead of the prompt
    /// card so one keystroke cannot answer both. A detach never asks - it ends nothing - so this
    /// card exists only for a `!term close` the operator typed while a program is running.
    pub(crate) fn key_term_ask(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if let Some(ask) = self.term_ask.take() {
            return ControlFlow::Break(match k {
                Key::Char('y') | Key::Char('Y') => {
                    // An ending is on its way, so the keys stop here: a byte written into a pty whose
                    // program is being signalled is a byte nobody reads. The row is filed when the
                    // daemon's `TermEnded` lands, and nothing is said here - that row is the disclosure.
                    if let Some(p) = self.term.as_mut()
                        && p.pane == Some(ask.pane)
                    {
                        p.closing = true;
                    }
                    Some(Action::TermClose { pane: ask.pane })
                }
                // Anything that is not a deliberate yes is the cancel, Esc included - the
                // only shape a destructive confirmation can have. It says what it did NOT do,
                // because a card that vanishes in silence reads as an act.
                _ => {
                    self.say(&format!(
                        "{} is still running — nothing was ended",
                        ask.line
                    ));
                    None
                }
            });
        }
        ControlFlow::Continue(())
    }

    /// A command of the operator's own asked them something, and this owns the keyboard: a typed
    /// character answers the card, not the next thing. Enter sends - an empty line included, since
    /// `Continue? [Y/n]` defaults - and Esc only puts the card away, refusing nothing.
    pub(crate) fn key_prompt(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if let Some(ask) = &self.prompt
            && !self.prompt_away
        {
            let req_id = ask.req_id.clone();
            match k {
                Key::Char(c) => self.prompt_buf.push(*c),
                Key::Paste(s) => self.prompt_buf.push_str(s.trim_end_matches(['\n', '\r'])),
                Key::Backspace => {
                    self.prompt_buf.pop();
                }
                Key::KillToStart | Key::KillToEnd => self.prompt_buf.clear(),
                Key::Enter => {
                    let line = std::mem::take(&mut self.prompt_buf);
                    self.prompt = None;
                    return ControlFlow::Break(Some(Action::PromptAnswer { req_id, line }));
                }
                Key::Esc | Key::CtrlC => {
                    self.prompt_buf.clear();
                    // Put away, not closed: the daemon keeps the request open and the run keeps
                    // waiting, which is why `App::submit` reads `self.prompt` - a bare line typed
                    // while the card is away must not become a prompt for the model.
                    self.prompt_away = true;
                    self.say(
                        "card put away — the command is still waiting · alt-a brings it back, \
                         and `!send LINE` answers it",
                    );
                    return ControlFlow::Break(None);
                }
                _ => {}
            }
            return ControlFlow::Break(None);
        }
        ControlFlow::Continue(())
    }

    /// A key the picker asked for owns the keyboard as the password field does: characters and
    /// pastes go into the buffer, Enter does both things in one verb - stores the key and takes the
    /// row - and Esc cancels with nothing stored. The composer draws a dot per character meanwhile.
    pub(crate) fn key_key_ask(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if let Some(ask) = self.key_ask.clone() {
            match k {
                Key::Char(c) => self.key_buf.push(*c),
                Key::Paste(s) => self.key_buf.push_str(s.trim_end_matches(['\n', '\r'])),
                Key::Backspace => {
                    self.key_buf.pop();
                }
                Key::KillToStart | Key::KillToEnd => self.key_buf.clear(),
                Key::Enter => {
                    let key = std::mem::take(&mut self.key_buf);
                    self.key_ask = None;
                    // An empty enter is a cancelled ask, not a stored empty key - the
                    // daemon would refuse it and the row was not taken.
                    if key.is_empty() {
                        self.say(crate::i18n::t("setup.key.no_key"));
                        return ControlFlow::Break(None);
                    }
                    // What the typed secret is for decides both what is said and what is sent:
                    // one card, two verbs, and a third is an arm here.
                    return match &ask.kind {
                        KeyKind::Provider => {
                            self.say(&crate::i18n::tf(
                                "setup.key.storing",
                                &[("provider", &ask.provider), ("choice", &ask.choice)],
                            ));
                            // The switch, then a re-read of the rows it changed - the same order the
                            // plain switch keeps, so the header names what answers now.
                            self.queued.push(Action::Settings);
                            // And, when the chooser was opened because the local model could not be
                            // reached, the default and the held message after it - `app::reach`. Not
                            // for a scope of children: that is not this conversation's default.
                            if self.model_scope == ModelScope::Conversation {
                                self.took_cloud_row(&ask.choice);
                            }
                            // The scope the card was on rides into the line, as it does on the plain
                            // path: a key pasted for a session's subagents is still theirs.
                            let scope = match self.model_scope {
                                ModelScope::Conversation => "",
                                ModelScope::Subagents => " --subagents",
                            };
                            ControlFlow::Break(Some(Action::Slash {
                                line: format!("models {} --key {}{scope}", ask.choice, key),
                            }))
                        }
                        // `/flowy login [SEAT] [--addr URL] --token …`: the words the operator
                        // typed beside the flag are carried, and the token is the only part the
                        // card supplies.
                        KeyKind::Flowy { rest } => {
                            self.say(crate::i18n::t("setup.flowy.sending"));
                            ControlFlow::Break(Some(Action::Slash {
                                line: format!("flowy login {rest}--token {key}"),
                            }))
                        }
                    };
                }
                Key::Esc | Key::CtrlC => {
                    self.key_buf.clear();
                    self.key_ask = None;
                    self.say(match ask.kind {
                        KeyKind::Provider => crate::i18n::t("setup.key.cancelled"),
                        KeyKind::Flowy { .. } => crate::i18n::t("setup.flowy.cancelled"),
                    });
                    return ControlFlow::Break(None);
                }
                _ => {}
            }
            return ControlFlow::Break(None);
        }
        ControlFlow::Continue(())
    }

    /// The card takes the keys: `↑` or `tab` from the composer, a click on one of its rows or on its
    /// reply box, or alt-a opening it. A card with rows starts on the marked row; one without has
    /// only its reply box to focus. The composer keeps whatever is in it - it is never the card's
    /// field (R688) - so nothing is held and nothing comes back afterwards.
    pub(crate) fn focus_card(&mut self) {
        let Some(d) = self.open.first() else {
            return;
        };
        self.card_focus = true;
        self.card_in_field = decision_rows(d) == 0;
    }

    /// The keys back to the composer: Esc on the card, ↓ or `tab` off its reply box. The card stays
    /// up and answers nothing, and its mark and its words stay where they are for the next visit.
    pub(crate) fn unfocus_card(&mut self) {
        self.card_focus = false;
        self.card_in_field = false;
    }

    /// Esc on a card that has the keys: back to the prompt, and a board question goes back onto
    /// its line, since it is not this session's to keep in front.
    fn esc_card(&mut self) {
        if self
            .open
            .first()
            .is_some_and(|d| crate::ui::cards::decision::is_board_ask(&d.req_id))
        {
            self.stash_front_card();
        }
        self.unfocus_card();
    }

    /// An open decision, before the composer: while it has the keys its rows and its reply box are
    /// the keyboard's, and while it does not, `↑` and `tab` are how it gets them. The composer's line
    /// is never the card's (R688): a character typed with a row marked is the start of a prompt, and
    /// the keys go back to the composer with it.
    pub(crate) fn key_decision(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        // Not while a draft card or the head's own leave card is drawn in front of it: ↑↓ and
        // the digits moved a ladder the operator could not see, and tab is the leave card's slot
        // (R654).
        let Some(d) = self
            .open
            .first()
            .cloned()
            .filter(|_| self.todo_draft.is_none() && self.key_ask.is_none() && !self.quit_card)
        else {
            return ControlFlow::Continue(());
        };
        let n = decision_rows(&d);
        // A question's digits are the characters of its answer, so only a permission's rows
        // are answered by number; see the digit arm below.
        let numbered = d.kind != "question";
        if !self.card_focus {
            return match k {
                // Esc puts the card away and answers nothing: the words in its box leave WITH it and
                // alt-a brings both back. The press is not handed to the editor, or a second Esc
                // would interrupt a turn the operator meant only to step away from.
                Key::Esc => {
                    self.put_question_away();
                    ControlFlow::Break(None)
                }
                // ↑ is the way up into the card, over an empty line or a half-typed one alike; `tab`
                // is the same move for a reader who thinks in tabs. The card starts on its marked
                // row, or in its reply box when it has no rows.
                Key::Up | Key::Tab => {
                    self.focus_card();
                    ControlFlow::Break(None)
                }
                _ => ControlFlow::Continue(()),
            };
        }
        if self.card_in_field {
            return self.key_card_field(k, &d, n);
        }
        match k {
            // Down the card: the next row, and off the last one into the reply box.
            Key::Down => {
                if n > 0 && self.sel + 1 < n {
                    self.sel += 1;
                } else {
                    self.card_in_field = true;
                }
            }
            Key::Up if n > 0 => {
                self.sel = if self.sel == 0 { n - 1 } else { self.sel - 1 };
            }
            // `tab` is the way to the card's reply box from any row, with the mark staying where it
            // is: an always-allow's glob is typed with that rung still marked, and `↓` from the last
            // row would have moved the mark onto whatever came after it. From the box, `tab` is
            // round to the composer.
            Key::Tab => self.card_in_field = true,
            // Esc is the way back to the prompt: the card stays up, its mark stays where it is.
            Key::Esc => self.esc_card(),
            // The marked row is the answer, with the card's own words beside it where the rung takes
            // them (a deny's reason, an always-allow's rule) and never the composer's line.
            Key::Enter if n > 0 => return ControlFlow::Break(self.answer_marked()),
            // A row number MARKS the row on a permission; Enter answers it. A question's rows carry
            // no number and its digits are text, so only a numbered ladder reads them.
            _ if numbered && digit_row(k, n).is_some() => {
                self.sel = digit_row(k, n).expect("just checked");
            }
            // Anything typed is a prompt on its way: the first character goes to the composer and
            // takes the keys there with it, so a line typed under a card is never its answer. The
            // card keeps its mark and waits.
            Key::Char(_) | Key::Paste(_) => {
                self.unfocus_card();
                return ControlFlow::Continue(());
            }
            // Everything else is not the card's and goes on down the dispatch as it would with no
            // card up: ctrl-c's quit pair, the page keys, alt-↑.
            _ => return ControlFlow::Continue(()),
        }
        ControlFlow::Break(None)
    }

    /// The card's reply box has the keys: what is typed goes into it, Enter sends it as the answer,
    /// and `↑`, `↓`, `tab` and Esc walk out of it - up to the last row, or down and round to the
    /// composer. Nothing here reaches the composer, so the prompt waiting in it cannot be spent.
    fn key_card_field(
        &mut self,
        k: &Key,
        d: &letibot_sessionlog::view::OpenDecision,
        n: usize,
    ) -> ControlFlow<Option<Action>> {
        match k {
            Key::Esc => self.esc_card(),
            Key::Tab | Key::Down => self.unfocus_card(),
            Key::Up => {
                if n > 0 {
                    self.card_in_field = false;
                    self.sel = n - 1;
                }
            }
            Key::Enter => return ControlFlow::Break(self.answer_from_field(d)),
            // ctrl-c on words in the box clears them, as it does in the composer; on an empty box it
            // is the way back to the prompt, and never the quit pair's first press.
            Key::CtrlC => {
                if self.card_field.text().is_empty() {
                    self.unfocus_card();
                } else {
                    self.card_field = letibot_ui::editor::Editor::new();
                }
            }
            Key::Click { .. } | Key::Press { .. } | Key::Drag { .. } | Key::Release { .. } => {
                return ControlFlow::Continue(());
            }
            _ => {
                let now = self.now_ms;
                return match k.composer() {
                    Some(key) => {
                        self.card_field.key(key, now);
                        ControlFlow::Break(None)
                    }
                    // A key the composer does not know is not the box's either: it goes on down the
                    // dispatch, as it would with no card up.
                    None => ControlFlow::Continue(()),
                };
            }
        }
        ControlFlow::Break(None)
    }

    /// The quit card owns the keys while it is open, ahead of every other list: it was opened by a
    /// key that means "I am leaving", and a stray arrow landing in the transcript under it would be
    /// a keystroke the operator aimed at the card.
    pub(crate) fn key_quit_card(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if self.quit_card {
            match k {
                Key::Up | Key::Down => {
                    self.quit_sel = 1 - self.quit_sel.min(1);
                    return ControlFlow::Break(None);
                }
                // A row number MARKS the row; Enter answers it. Answering on the digit let a `2`
                // typed as the first character of a line stop the daemon with every job in it, while
                // the bar said "1/2 or up/down then enter". A digit is a move now, and Enter answers.
                _ if self.editor.text().is_empty() && digit_row(k, 2).is_some() => {
                    self.quit_sel = digit_row(k, 2).expect("just checked");
                    return ControlFlow::Break(None);
                }
                // Enter has the digits' empty-composer guard: words typed after the
                // card opened were lost on an Enter that quit.
                Key::Enter if !self.editor.text().is_empty() => {
                    self.say(
                        "the composer has words in it — clear them (ctrl-c) to choose, or esc \
                         stays",
                    );
                    return ControlFlow::Break(None);
                }
                // A quit would discard every buffer the pane holds, and a pane put away with
                // ctrl-e shows none of them: the first Enter only asks. The second one leaves.
                Key::Enter if !self.quit_armed && !self.modified_buffers().is_empty() => {
                    self.quit_armed = true;
                    self.say(
                        "the editor has unsaved edits — enter again leaves without saving, or e \
                         shows them",
                    );
                    return ControlFlow::Break(None);
                }
                Key::Enter => {
                    self.quit_card = false;
                    self.quit_armed = false;
                    self.quit = true;
                    return ControlFlow::Break(Some(if self.quit_sel == 0 {
                        Action::Quit
                    } else {
                        Action::StopDaemon
                    }));
                }
                // The card's offer to show what it counts, on the digits' empty-composer rule: a
                // letter typed into a draft must not be swallowed by the card above it.
                _ if self.editor.text().is_empty()
                    && matches!(k, Key::Char('e' | 'E'))
                    && !self.modified_buffers().is_empty() =>
                {
                    self.show_modified_buffers();
                    return ControlFlow::Break(None);
                }
                // Esc is "I did not mean to leave", which is the answer a card
                // like this has to have - the alternative is an operator who
                // hit Ctrl+C twice by habit and cannot take it back.
                Key::Esc | Key::CtrlC => {
                    self.quit_card = false;
                    self.quit_armed = false;
                    self.say("staying");
                    return ControlFlow::Break(None);
                }
                _ => {}
            }
        }
        ControlFlow::Continue(())
    }

    /// An open picker owns Up/Down, Enter and the digits while it is the card in the slot. A
    /// half-typed line's Enter means the line, handled in `pick_mode`. The model card handles its
    /// own keys.
    pub(crate) fn key_pick(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if !self.pick_card_up() {
            return ControlFlow::Continue(());
        }
        let Some(subject) = self.pick else {
            return ControlFlow::Continue(());
        };
        if subject == Pick::Model {
            return self.key_model_card(k);
        }
        let choices = self
            .pick_values()
            .into_iter()
            .map(|(v, _)| v)
            .collect::<Vec<_>>();
        let n = choices.len();
        match k {
            Key::Up if n > 0 => {
                self.mode_sel = if self.mode_sel == 0 {
                    n - 1
                } else {
                    self.mode_sel - 1
                };
                // The reader has taken the cursor, so a settings answer landing from
                // here on must not move it - see [`App::pick_unseeded`]. A worse defect
                // than the one the re-seed fixes: a cursor that jumps while they arrow.
                self.pick_unseeded = false;
                return ControlFlow::Break(None);
            }
            Key::Down if n > 0 => {
                self.mode_sel = (self.mode_sel + 1) % n;
                self.pick_unseeded = false;
                return ControlFlow::Break(None);
            }
            Key::Enter if self.editor.text().is_empty() => {
                if n == 0 {
                    // A daemon older than protocol 18 sends no choices; the
                    // pane says so rather than cycling a list it made up -
                    // the same words the config pane's mode row says.
                    self.say("this daemon does not send the mode list; use `/mode NAME`");
                    return ControlFlow::Break(None);
                }
                // The fork card's rows are places in the conversation, so Enter takes the row the
                // cursor is on rather than the label under it: two turns can read alike.
                if subject == Pick::Fork {
                    return ControlFlow::Break(self.take_fork_row());
                }
                let name = choices[self.mode_sel.min(n - 1)].clone();
                return ControlFlow::Break(self.take_pick(name));
            }
            // A row number MARKS the row and Enter answers it, as on the ladder and the quit
            // card: answering on the digit took the `2` of a free-text answer meant for the
            // card in front.
            _ if self.editor.text().is_empty() && digit_row(k, n).is_some() => {
                self.mode_sel = digit_row(k, n).expect("just checked");
                self.pick_unseeded = false;
                return ControlFlow::Break(None);
            }
            // Esc leaves the setting alone and closes the card - the card's own key now,
            // because the card is in front of any surface, not one arm of a
            // block that closed every pane and card at once. It SAYS so: a setup card that
            // vanishes in silence reads as an act, and the operator cannot tell a cancelled
            // setting from one that was applied.
            Key::Esc | Key::CtrlC => {
                self.pick = None;
                self.say(&format!("cancelled — {} did not change", subject.setting()));
                return ControlFlow::Break(None);
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }

    /// The model card's keys, all of them: its line is the card's own search field, so a letter that
    /// fell through would start a line in the composer under it. Esc steps back one level at a time
    /// - the query, then the open provider, then the card.
    fn key_model_card(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        let n = self.model_rows().1.len();
        match k {
            Key::Esc | Key::CtrlC => self.model_card_back(),
            Key::Enter => {
                if n == 0 && self.model_choices().is_empty() {
                    self.say(
                        "this daemon does not send the model list; use `/models PROVIDER/MODEL`",
                    );
                    return ControlFlow::Break(None);
                }
                if n == 0 {
                    self.say(&format!(
                        "no model matches {:?} — esc clears the line",
                        self.model_query
                    ));
                    return ControlFlow::Break(None);
                }
                return ControlFlow::Break(self.model_card_enter());
            }
            // Right opens the provider under the cursor, the way Enter does; on a model it means
            // nothing, since a model has nothing under it.
            Key::Right if self.model_query.is_empty() => {
                let (_, takes) = self.model_rows();
                if matches!(takes.get(self.mode_sel), Some(Take::Provider { .. })) {
                    return ControlFlow::Break(self.model_card_enter());
                }
            }
            // Left is the way back: the query first, then the provider that is open.
            Key::Left => {
                if !self.model_query.is_empty() {
                    self.model_query.clear();
                    self.mode_sel = 0;
                } else if self.model_open.is_some() {
                    self.model_open = None;
                    self.mode_sel = 0;
                }
            }
            Key::Up if n > 0 => {
                self.mode_sel = if self.mode_sel == 0 {
                    n - 1
                } else {
                    self.mode_sel - 1
                };
                self.pick_unseeded = false;
            }
            Key::Down if n > 0 => {
                self.mode_sel = (self.mode_sel + 1) % n;
                self.pick_unseeded = false;
            }
            // A page is ten rows: the card can be longer than the screen, and an arrow per row is
            // the wrong tool for a provider with twenty models.
            Key::PageDown if n > 0 => {
                self.mode_sel = (self.mode_sel + 10).min(n - 1);
                self.pick_unseeded = false;
            }
            Key::PageUp if n > 0 => {
                self.mode_sel = self.mode_sel.saturating_sub(10);
                self.pick_unseeded = false;
            }
            // The query is the card's own line, so a backspace on an empty one steps back rather
            // than doing nothing: it is the same key a reader deletes a provider with.
            Key::Backspace => {
                if self.model_query.pop().is_some() {
                    self.mode_sel = 0;
                    self.pick_unseeded = false;
                } else {
                    self.model_card_back();
                }
            }
            Key::KillToStart | Key::KillToEnd => {
                self.model_query.clear();
                self.mode_sel = 0;
            }
            // Tab has ONE meaning per level, and the card's own line names which: under an open
            // provider it walks that provider's doors (two doors of one catalogue serve the same
            // models, and which wire answers is the operator's call); at the top level it walks the
            // card's SCOPE, because a model taken here applies to the conversation or to the
            // session's subagents and nothing on the screen said which.
            Key::Tab => match self.model_open.is_some() {
                true => self.model_next_door(),
                false => {
                    if self.model_scope_row_of(ModelScope::Subagents).is_some() {
                        self.model_scope = self.model_scope.next();
                        // New scope, new in-force row: the mark and the cursor move with it, or the
                        // card would point at a model that is not this scope's.
                        self.seed_pick();
                    } else {
                        self.say(
                            "this daemon has no scope for this session's subagents — `/models NAME \
                             --subagents` needs a newer daemon",
                        );
                    }
                }
            },
            Key::Char(c) if !c.is_control() => {
                self.model_query.push(*c);
                // A new query is a new list, so the cursor starts at its best hit again.
                self.mode_sel = 0;
                self.pick_unseeded = false;
            }
            Key::Paste(t) => {
                self.model_query
                    .push_str(&t.chars().filter(|c| !c.is_control()).collect::<String>());
                self.mode_sel = 0;
                self.pick_unseeded = false;
            }
            _ => {}
        }
        ControlFlow::Break(None)
    }
}
