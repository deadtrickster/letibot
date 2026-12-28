//! "When to switch?": the one question `/models` asks while a turn is in flight, through the
//! question door (`limit_hook`'s `ask_user` is the precedent), and the cell the asking thread and
//! the running turn meet through.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::Bell;
use letibot_tools::builtins::intent::{AskError, Question, QuestionAnswer};

use super::limit_hook::QuestionSlot;
use super::models::{PendingSwitch, SwitchWhen, model_name_of, over_the_window};
use super::{Harness, HarnessError};
use crate::config::ProviderConfig;

/// How long the card waits. The question door's own budget, named here because a switch nobody
/// chose waits for the turn to end at the deadline, and that is today's `/models NAME`.
pub(crate) const WHEN_PATIENCE: Duration = Duration::from_secs(300);

/// The moments the card offers while a turn is in flight, in the order its rows draw them: the
/// turn's end, the next round, this call, the next fold. The children's card offers the same four.
pub(crate) const MID_TURN_MOMENTS: [SwitchWhen; 4] = [
    SwitchWhen::TurnEnd,
    SwitchWhen::NextRound,
    SwitchWhen::Now,
    SwitchWhen::OnCompaction,
];

/// The same card between turns: a round is nothing to wait for when none runs and this call is
/// nothing to cancel, so what is left is the next turn and the next fold - and the difference
/// between them is the whole question a line that names no moment asks.
pub(crate) const BETWEEN_TURNS_MOMENTS: [SwitchWhen; 2] =
    [SwitchWhen::TurnEnd, SwitchWhen::OnCompaction];

/// Which list a card is built from. The children's card keeps the four wherever it is posed:
/// `--subagents` is a scope, not a moment. The card's CANCEL is the option after this list on
/// either card, so its index is `offered_moments(..).len()` read at the answer's door.
pub(crate) fn offered_moments(subagents: bool, between_turns: bool) -> &'static [SwitchWhen] {
    match (subagents, between_turns) {
        (false, true) => &BETWEEN_TURNS_MOMENTS,
        _ => &MID_TURN_MOMENTS,
    }
}

/// What the card's costs are computed from, read off the harness at every round's start: the
/// conversation's count in the window's own units, and what the wall reserves for a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SwitchFacts {
    /// The conversation, in the units its wall is judged in.
    pub(crate) tokens: u64,
    pub(crate) headroom: u64,
    /// What answers now, in `/models`' spelling.
    pub(crate) now: String,
    /// The daemon's own server answers: an interrupted local round keeps its half answer, which is
    /// the one way "now" differs between the two paths.
    pub(crate) local: bool,
}

/// What the cell holds at one moment.
#[derive(Debug)]
pub(crate) enum Asked {
    /// A card is up for `target`: a second ask waits for the first to be answered.
    Open { target: String, line: String },
    /// A shortcut's line the turn has not read yet, `now` or `next-round`: resolved where it is applied.
    Line { line: String, when: SwitchWhen },
    /// A card answered. The choice is resolved here, since the card's costs needed it.
    Answered {
        choice: Option<ProviderConfig>,
        target: String,
        when: SwitchWhen,
        by: String,
        /// The line was `/models … --subagents`: the moment belongs to this session's CHILDREN and
        /// this session's own turns do not move.
        subagents: bool,
    },
    /// The card's CANCEL: no switch at all. Not a moment, so not a `SwitchWhen` - and not carried
    /// in an `AskedSwitch` either, which would have to invent a moment it does not have. The turn
    /// takes it by name ([`SwitchAsk::take_cancel`]) and acts through the one door a called-off
    /// switch has, `Harness::call_off_the_pending_switch`.
    Cancelled {
        target: String,
        /// Who answered, so the refusal of an agent's cancel can name the seat it came from.
        by: String,
    },
}

/// A card answered, or a shortcut taken, as the turn reads it.
pub(crate) struct AskedSwitch {
    pub(crate) choice: Option<ProviderConfig>,
    pub(crate) target: String,
    pub(crate) when: SwitchWhen,
    /// Who chose: the head's identity, or `shortcut` for the pending line's own two.
    pub(crate) by: String,
    /// `--subagents`: the target is what this session's children run on, and `inherit` means *back
    /// to the tree's `[subagents] model`*. The turn forwards it; its own model does not move.
    pub(crate) subagents: bool,
}

/// The rendezvous, one per session and shared by the harness, every `HubSteering` and the asking
/// thread. No `&mut self` method, for the reason `Answers` has none.
pub(crate) struct SwitchAsk {
    pub(crate) cell: Mutex<Option<Asked>>,
    /// The operator chose `now` with a call in flight: the steering source's next poll returns an
    /// urgent message, and the engine closes the connection there.
    pub(crate) abort: AtomicBool,
    /// That urgent message was handed to the engine, so the round that comes back aborted is this
    /// ask's and not an interrupt's.
    pub(crate) aborted: AtomicBool,
    pub(crate) facts: Mutex<Option<SwitchFacts>>,
    pub(crate) question: QuestionSlot,
    pub(crate) bell: Arc<Bell>,
    pub(crate) session_id: String,
    /// The session's OWN providers file, the one its provider is built from: a name resolved out of
    /// the box default is one this session may not be able to run, so every read here - the
    /// shortcut's line, the card's costs - takes this rather than the machine's.
    pub(crate) providers_file: Option<std::path::PathBuf>,
    /// Where a line the poll took up is kept until its boundary, for a daemon that dies before it.
    store: Option<crate::config::StoreAt>,
    /// Where a waiting switch is SAID. The door that takes a `next-round` or `now` line up is often
    /// the steering poll, which has no way back to the harness, so the row is written here - and a
    /// parent reading its child's row sees the wait rather than the model the wait will replace.
    pub(crate) registry: Arc<letibot_sessionlog::registry::Registry>,
    /// The row THIS door last published: the line it merged, with its model and moment. One key is
    /// shared with the switch a turn pends at its boundary, so "take my row out" has to mean *if it
    /// is still mine* - a blind drop would take the pended switch's line with it and leave the head
    /// with nothing to draw until the next full publish.
    wrote: Mutex<Option<letibot_sessionlog::protocol::SettingRow>>,
    /// The row a switch PENDED at a boundary stands for, as the harness last published it: written by
    /// `publish_settings`, which is where the harness reads its own `pending_switch`. This door
    /// cannot see that field, and a line coming off must put the pended row back rather than leave
    /// the key empty - the two facts are one key.
    pended: Mutex<Option<letibot_sessionlog::protocol::SettingRow>>,
    /// The open card's target a shortcut promoted from its turn-end default, for the sentence
    /// naming the promotion (the default is not stored until the turn reads the shortcut).
    promoted: Mutex<Option<String>>,
    /// A shortcut line the steering poll already said in `model_switch_pending`, so the turn's
    /// later reading of the same line does not say it twice.
    warned_line: Mutex<Option<(String, SwitchWhen)>>,
}

impl SwitchAsk {
    pub(crate) fn new(
        question: QuestionSlot,
        bell: Arc<Bell>,
        session_id: String,
        providers_file: Option<std::path::PathBuf>,
        store: Option<crate::config::StoreAt>,
        registry: Arc<letibot_sessionlog::registry::Registry>,
    ) -> Self {
        SwitchAsk {
            cell: Mutex::new(None),
            abort: AtomicBool::new(false),
            aborted: AtomicBool::new(false),
            facts: Mutex::new(None),
            question,
            bell,
            session_id,
            providers_file,
            store,
            registry,
            wrote: Mutex::new(None),
            pended: Mutex::new(None),
            promoted: Mutex::new(None),
            warned_line: Mutex::new(None),
        }
    }

    /// Remember that `target` for `when` was already said, by the steering poll.
    pub(crate) fn note_line_warned(&self, target: &str, when: SwitchWhen) {
        *self.warned_line.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((target.to_string(), when));
    }

    /// Whether this line was already said, taken once.
    pub(crate) fn take_line_warned(&self, target: &str, when: SwitchWhen) -> bool {
        let mut g = self.warned_line.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some((t, w)) if t == target && *w == when => {
                g.take();
                true
            }
            _ => false,
        }
    }

    /// What answers now, as the card's sentence names it.
    pub(crate) fn now_name(&self) -> String {
        self.facts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|f| f.now.clone())
            .unwrap_or_else(|| "the model this turn started on".into())
    }

    /// An open card the turn ended under: its line, taken so the end can apply the default.
    pub(crate) fn take_open_default(&self) -> Option<String> {
        let mut g = self.lock();
        if matches!(g.as_ref(), Some(Asked::Open { .. }))
            && let Some(Asked::Open { line, .. }) = g.take()
        {
            return Some(line);
        }
        None
    }

    /// The open target a shortcut promoted from the turn-end default, taken once.
    pub(crate) fn take_promoted(&self) -> Option<String> {
        self.promoted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// The row a switch pended at a boundary stands for, as the harness just published it (`None`
    /// when nothing is pended). Called from the one place that reads the harness's own
    /// `pending_switch` for the row, so the two cannot drift into two opinions about the key.
    pub(crate) fn note_pended(&self, row: Option<letibot_sessionlog::protocol::SettingRow>) {
        *self.pended.lock().unwrap_or_else(|e| e.into_inner()) = row;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Asked>> {
        self.cell.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear(&self) {
        let was_line = matches!(*self.lock(), Some(Asked::Line { .. }));
        *self.lock() = None;
        self.sync_pending_row(was_line);
    }

    /// The settings row the stash stands for, or `None` when nothing waits: the SAME row `/models`
    /// publishes for a switch pended at a boundary, so the wait is one fact in one row whichever
    /// door took the line. Read by the harness's assembly, so a republish keeps it. The row's VALUE
    /// is the model, which is the line's second word - the same reading the turn's own door takes.
    pub(crate) fn pending_row(&self) -> Option<letibot_sessionlog::protocol::SettingRow> {
        match self.lock().as_ref()? {
            Asked::Line { line, when } => {
                let target = line.split_whitespace().nth(1).unwrap_or_default();
                Some(super::models::SwitchWhen::row_for(target, *when))
            }
            _ => None,
        }
    }

    /// Say the stash to the registry: the row goes in while a line stands, and comes out when one
    /// that stood is gone. Every mutation of the cell ends here, so the row cannot outlive the cell
    /// or arrive before it.
    ///
    /// A line and a switch pended at a boundary are two facts under ONE key, so the row that goes in
    /// when a line comes off is not always nothing: when a switch is still pended its own row is put
    /// back, and a row that is neither that one's nor this door's is left alone.
    fn sync_pending_row(&self, was_line: bool) {
        match self.pending_row() {
            Some(row) => {
                self.registry.merge_setting(&self.session_id, row.clone());
                *self.wrote.lock().unwrap_or_else(|e| e.into_inner()) = Some(row);
            }
            None if was_line => {
                let mine = self.wrote.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(row) = self
                    .pended
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    self.registry.merge_setting(&self.session_id, row);
                    return;
                }
                let now = self
                    .registry
                    .settings(&self.session_id)
                    .into_iter()
                    .find(|r| r.key == letibot_sessionlog::protocol::MODELS_PENDING_KEY);
                if now.is_some() && now == mine {
                    self.registry.drop_setting(
                        &self.session_id,
                        letibot_sessionlog::protocol::MODELS_PENDING_KEY,
                    );
                }
            }
            None => {}
        }
    }

    /// Whether an answer or shortcut is waiting to be read, without taking an open card.
    pub(crate) fn has_answer(&self) -> bool {
        matches!(
            self.lock().as_ref(),
            Some(Asked::Answered { .. } | Asked::Line { .. } | Asked::Cancelled { .. })
        )
    }

    /// Whether a cancel for the switch is waiting to be heard; taken by the poll that hears it.
    pub(crate) fn take_abort(&self) -> bool {
        self.abort.swap(false, Ordering::SeqCst)
    }

    /// The flag the abort's own poll raised, taken by the turn that reads the aborted round.
    pub(crate) fn take_aborted(&self) -> bool {
        self.aborted.swap(false, Ordering::SeqCst)
    }

    /// Stand the cancel down: the turn read the answer with no call in flight to cancel.
    pub(crate) fn stand_down(&self) {
        self.abort.store(false, Ordering::SeqCst);
        self.aborted.store(false, Ordering::SeqCst);
    }

    /// Note the facts the next card is priced from. Per round, and cheap.
    pub(crate) fn note(&self, facts: SwitchFacts) {
        *self.facts.lock().unwrap_or_else(|e| e.into_inner()) = Some(facts);
    }

    /// A card's answer written into the cell, by the asking thread. Either answer ENDS a stashed
    /// shortcut line - the operator's act is the later fact - and the row that said that wait goes
    /// with it, which only this door can say: the answer arrives on the question thread, where the
    /// harness that owns the row is not.
    fn set_answer(&self, asked: Asked) {
        let was_line = matches!(*self.lock(), Some(Asked::Line { .. }));
        *self.lock() = Some(asked);
        self.sync_pending_row(was_line);
    }

    /// What the turn should act on, taken: an answered card, or a shortcut's line resolved through
    /// the one rule every switch goes through. `Open`, an empty cell and the card's CANCEL answer
    /// `None` - a cancel is no switch, and the turn asks for it by name first.
    pub(crate) fn resolve(&self) -> Option<Result<AskedSwitch, String>> {
        // An open card or a cancel is not a switch: leave the cell as it is, so a boundary does
        // not consume the card the person is still looking at.
        if !matches!(
            self.lock().as_ref(),
            Some(Asked::Answered { .. } | Asked::Line { .. })
        ) {
            return None;
        }
        let taken = self.lock().take()?;
        let was_line = matches!(taken, Asked::Line { .. });
        let out = match taken {
            Asked::Answered {
                choice,
                target,
                when,
                by,
                subagents,
            } => Some(Ok(AskedSwitch {
                choice,
                target,
                when,
                by,
                subagents,
            })),
            Asked::Line { line, when } => {
                Some(resolve_line(&line, self.providers_file.as_deref()).map(
                    |(choice, target, subagents)| AskedSwitch {
                        choice,
                        target,
                        when,
                        by: "shortcut".into(),
                        subagents,
                    },
                ))
            }
            Asked::Open { .. } | Asked::Cancelled { .. } => None,
        };
        self.sync_pending_row(was_line);
        out
    }

    /// The card's cancel, taken: the target the switch was waiting on, and the identity that
    /// answered. Every door that reads a switch asks for this BEFORE [`Self::resolve`], because a
    /// cancel is not a switch and must not be read as one that was never answered.
    pub(crate) fn take_cancel(&self) -> Option<(String, String)> {
        let mut cell = self.lock();
        match cell.take() {
            Some(Asked::Cancelled { target, by }) => Some((target, by)),
            other => {
                *cell = other;
                None
            }
        }
    }

    /// A shortcut's line taken by the steering poll, which cannot resolve it: left for the turn.
    pub(crate) fn stash_line(&self, line: String, when: SwitchWhen) {
        let target = line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string();
        {
            let mut g = self.lock();
            if let Some(Asked::Open { target: open, .. }) = g.as_ref()
                && *open == target
            {
                *self.promoted.lock().unwrap_or_else(|e| e.into_inner()) = Some(open.clone());
            }
            *g = Some(Asked::Line { line, when });
        }
        self.sync_pending_row(true);
        if when == SwitchWhen::Now {
            self.abort.store(true, Ordering::SeqCst);
        }
    }

    /// Keep a taken-up line's switch in the store. The poll answers the asker here and the boundary
    /// that makes the switch may be minutes away, so a restart between the two must still find it.
    pub(crate) fn keep_line(
        &self,
        hub: &Hub,
        choice: &Option<ProviderConfig>,
        target: &str,
        when: SwitchWhen,
    ) {
        let Some(at) = &self.store else { return };
        let payload = super::models::SwitchPayload::of(choice, target, when);
        let kept = at
            .open_existing()
            .map_err(|e| e.to_string())
            .and_then(|s| super::models::put_switch(&s, &self.session_id, &payload));
        if let Err(why) = kept {
            hub.warn(
                "model_switch_not_kept",
                format!(
                    "the switch to {target} could not be written to the store ({why}), so a \
                     restart before it is made forgets it"
                ),
            );
        }
    }

    /// A line `models NAME when` taken up while a turn is in flight: pose the question, on its
    /// own thread. `Err` is why nothing was asked, in the words the operator reads.
    ///
    /// `between_turns` is the other door: no call is in flight, so the card offers two moments
    /// instead of four, and a timeout means the switch is made at once.
    pub(crate) fn ask_when(
        self: &Arc<Self>,
        hub: &Arc<Hub>,
        line: String,
        between_turns: bool,
    ) -> Result<(), String> {
        let target = crate::slash::echo(&line)
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string();
        {
            let mut g = self.lock();
            match g.as_ref() {
                Some(Asked::Open { target: open, .. }) => {
                    return Err(format!(
                        "a card is already asking when to switch to {open}; answer it - this line \
                         changed nothing"
                    ));
                }
                Some(_) => {
                    return Err(
                        "a switch this turn has not read yet is waiting for its moment; this line \
                         changed nothing"
                            .into(),
                    );
                }
                None => {}
            }
            *g = Some(Asked::Open {
                target: target.clone(),
                line: line.clone(),
            });
        }
        let (ask, hub) = (self.clone(), hub.clone());
        std::thread::Builder::new()
            .name("switch-when".into())
            .spawn(move || the_ask(ask, hub, line, between_turns))
            .map_err(|e| {
                self.clear();
                format!("the question thread could not be started: {e}")
            })?;
        Ok(())
    }
}

/// `models NAME [when-word]` resolved: the choice and its switch name, through the one rule, and
/// which SCOPE the line is about. A fleet model is refused the way a running turn refuses it - in the
/// conversation's scope; for the subagents' it is a legitimate target and the last member is the name.
/// `pub(crate)` for `HubSteering::switch_asked`'s reason: a stalled round answers a plain line at
/// pickup, so the rule is read there too rather than left for the round that may never return.
pub(crate) fn resolve_line(
    line: &str,
    file: Option<&std::path::Path>,
) -> Result<(Option<ProviderConfig>, String, bool), String> {
    let crate::slash::Slash::ModelsSet {
        provider,
        model,
        key,
        subagents,
        ..
    } = crate::slash::Slash::parse(line)
    else {
        return Err(format!("/{line}: not a model switch"));
    };
    // The key a line pasted is stored here, as it is on the base path: a credential is not a
    // preference, and a switch that dropped it would make somebody paste it twice.
    match crate::slash::models_request(&provider, model.as_deref(), key.as_deref(), subagents, file)
        .map_err(|lines| lines.join("; "))?
    {
        crate::slash::ModelsRequest::Subagents { target, .. } => Ok((
            None,
            target.unwrap_or_else(|| crate::slash::INHERIT.to_string()),
            true,
        )),
        crate::slash::ModelsRequest::Conversation(choice, _) => match *choice {
            crate::slash::ModelChoice::Metered(pc) => {
                let target = model_name_of(&Some(pc.clone()));
                Ok((Some(pc), target, false))
            }
            crate::slash::ModelChoice::OwnServer => Ok((None, "local".into(), false)),
            crate::slash::ModelChoice::Local(m) => Err(format!(
                "`{}` is a fleet model, and switching to it re-seats the conversation, which a turn \
                 in flight cannot carry",
                m.name
            )),
        },
    }
}

/// The whole of `/models NAME when` on the asking thread: resolve, pose with each choice's cost,
/// and leave the answer for the turn to apply where its moment comes. `between_turns` says which
/// card this is; the answer it leaves is read by the same two doors either way.
fn the_ask(ask: Arc<SwitchAsk>, hub: Arc<Hub>, line: String, between_turns: bool) {
    let echo = crate::slash::echo(&line);
    let (choice, target, subagents) = match resolve_line(&echo, ask.providers_file.as_deref()) {
        Ok(x) => x,
        Err(why) => {
            ask.clear();
            hub.warn("slash_refused", format!("/{echo}\n{why}"));
            return;
        }
    };
    let window = choice.as_ref().and_then(|pc| {
        letibot_provider::registry::lookup(&pc.name, None)
            .ok()
            .and_then(|p| {
                p.window(
                    pc.model.as_deref(),
                    &letibot_provider::catalogue::Catalogue::load(),
                )
            })
    });
    // The conversation's own size prices ITS switch. The subagents' card needs no such fact - each
    // child's cost is that child's, and the card says so rather than borrowing this session's
    // numbers - so the SCOPE decides the card, and a fact that no round has measured only refuses
    // the conversation's.
    let facts = ask.facts.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if facts.is_none() && !subagents {
        ask.clear();
        hub.warn(
            "model_switch_not_asked",
            format!(
                "when to switch to {target} was not asked: no round has run on this turn, so \
                     the conversation's size is not known yet. `/models {target}` switches at the \
                     end of the turn"
            ),
        );
        return;
    };
    let Some(asker) = ask
        .question
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    else {
        ask.clear();
        hub.warn(
            "model_switch_not_asked",
            "`ask_user` has no head to ask in this session, so nobody was asked when to switch; \
             nothing changed",
        );
        return;
    };
    // WHICH card is the SCOPE's, and not the facts': a turn notes them at its start, so `facts` is
    // `Some` for every ask a running turn makes. Asking by `facts` posed the conversation's card
    // (with this conversation's token count, and rows promising that THIS session finishes on the
    // model) for a switch that moves the children and leaves this session where it is.
    let offered = offered_moments(subagents, between_turns);
    let q = match (subagents, &facts) {
        (true, _) => children_question(&target, window),
        (false, Some(facts)) if between_turns => between_turns_question(&target, window, facts),
        (false, Some(facts)) => the_question(&target, window, facts),
        // Unreachable: the conversation's arm above refused a turn that had measured nothing.
        (false, None) => return,
    };
    let (when, by, note) = match asker.ask(&q) {
        Ok((a, by)) => {
            // The cancel is asked for BEFORE the moments: it is an option of the same card, and an
            // option index that names no moment would otherwise be read as "nobody chose".
            if cancelled(&a, offered.len()) {
                // The CHILDREN's card has no record to call off: a children's switch is never pended
                // for a moment (`apply_queued_model` asks for it without recording one), so its cancel
                // is the operator hearing that nothing moves - and it must not reach for this
                // session's own pending switch, which is another question's answer entirely.
                if subagents {
                    ask.clear();
                    hub.warn(
                        "model_switch_not_asked",
                        format!(
                            "the switch to {target} for this session's subagents was cancelled: they \
                             stay on the model they run on now, and `/models {target} --subagents` \
                             switches them at the next child"
                        ),
                    );
                    return;
                }
                // A model's seat may not call a switch off. This is the rule an option carrying an
                // operator verb already has (`answers.rs::run_their_verb`), and the same predicate:
                // cancelling is the operator's act, so an agent that answered it changes nothing and
                // the switch keeps waiting for its moment.
                if letibot_sessionlog::is_agent_identity(&by) {
                    ask.clear();
                    hub.warn(
                        "model_switch_not_asked",
                        format!(
                            "the cancel of the switch to {target} came from `{by}`, which is not the \
                             operator's own seat, so it was not taken: the switch still waits for its \
                             moment, and `/models {target}` switches at the end of the turn"
                        ),
                    );
                    return;
                }
                ask.set_answer(Asked::Cancelled { target, by });
                ask.bell.ring_wake(&ask.session_id);
                hub.wake_its_own_reader();
                return;
            }
            match chosen(&a, offered) {
                Some(when) => (when, by, None),
                // Words that named no choice, or an abstention: nothing changed, and said.
                None => {
                    ask.clear();
                    hub.warn(
                        "model_switch_not_asked",
                        format!(
                            "nobody chose when to switch to {target}, so nothing changed: `/models \
                             {target}` {}",
                            if between_turns {
                                "makes the switch at once"
                            } else {
                                "switches at the end of the turn"
                            }
                        ),
                    );
                    return;
                }
            }
        }
        Err(AskError::Expired(_)) => (
            SwitchWhen::TurnEnd,
            "timeout".into(),
            Some(if between_turns {
                // Nothing is in flight to keep waiting, so the moment the card opened with is the
                // one the line meant before the question existed.
                format!(
                    "nobody chose when to switch to {target} before the deadline, so it is made \
                     now, as `/models {target}` always has"
                )
            } else {
                format!(
                    "nobody chose when to switch to {target} before the deadline, so the switch \
                     waits for the turn to end, as `/models {target}` always has"
                )
            }),
        ),
        Err(e) => {
            // A card cancelled by a stop was never answered: leave the open cell for the turn's
            // end to apply its turn-end default instead of silently dropping the line.
            if matches!(e, AskError::Unanswered(_)) {
                return;
            }
            ask.clear();
            hub.warn(
                "model_switch_not_asked",
                format!("when to switch to {target} was not answered ({e:?}), so nothing changed"),
            );
            return;
        }
    };
    if let Some(said) = note {
        hub.warn("model_switch_defaulted", said);
    }
    ask.set_answer(Asked::Answered {
        choice,
        target: target.clone(),
        when,
        by,
        subagents,
    });
    if when == SwitchWhen::Now && !subagents {
        ask.abort.store(true, Ordering::SeqCst);
    }
    // Between turns the worker is asleep on the bell; a court's own reader is woken apart.
    ask.bell.ring_wake(&ask.session_id);
    hub.wake_its_own_reader();
}

/// Which moment an answer chose. An option index first, read off the moments the card offered; the
/// row numbers are the card's, so an index means what the row it names says. Then words that name
/// one of them. The cancel is the option after the list and is NOT a moment: [`cancelled`] reads
/// it, before this.
fn chosen(a: &QuestionAnswer, offered: &[SwitchWhen]) -> Option<SwitchWhen> {
    if let Some(i) = a.option {
        return offered.get(i).copied();
    }
    if a.abstain {
        return None;
    }
    let words = format!(
        "{} {}",
        a.free.as_deref().unwrap_or_default(),
        a.note.as_deref().unwrap_or_default()
    )
    .to_ascii_lowercase();
    let said = if words.contains("compact") {
        SwitchWhen::OnCompaction
    } else if words.contains("now") {
        SwitchWhen::Now
    } else if words.contains("round") {
        SwitchWhen::NextRound
    } else if words.contains("turn") || words.contains("end") {
        SwitchWhen::TurnEnd
    } else {
        return None;
    };
    // A word naming a moment this card did not offer means the sooner one it did. Answering
    // "nobody chose" would leave the switch where the word said not to leave it.
    if offered.contains(&said) {
        Some(said)
    } else {
        offered.first().copied()
    }
}

/// The card's CANCEL: its last option - one past the moments on offer, so the card's own rows
/// decide where it ends - or words that say make no switch at all. Read before [`chosen`], because
/// "stay on it for now" means the model already on, not the round.
fn cancelled(a: &QuestionAnswer, cancel_at: usize) -> bool {
    // An explicit abstention is never an act, whatever index came with it: the cancel is a decision
    // to leave the switch where it waits, and "no preference" is not that decision.
    if a.abstain {
        return false;
    }
    if let Some(i) = a.option {
        return i == cancel_at;
    }
    let words = format!(
        "{} {}",
        a.free.as_deref().unwrap_or_default(),
        a.note.as_deref().unwrap_or_default()
    )
    .to_ascii_lowercase();
    words.contains("cancel") || words.contains("stay") || words.contains("no switch")
}

/// The card for a scope of CHILDREN: the moments and the cancel, each in the child's own terms. No
/// wall or cache arithmetic is borrowed from this session - every number on it would be one
/// conversation's, and a child that moves pays for its own - so each row says what happens to the
/// children and when. The option numbers are the conversation card's, so one answer means one thing.
pub(crate) fn children_question(target: &str, window: Option<u64>) -> Question {
    let wall = match window {
        Some(w) => format!(
            " A child that moves is planned against {target}'s {w}-token window, so one already over \
             it compacts at the wall before it goes on there."
        ),
        None => String::new(),
    };
    Question {
        text: format!("when should this session's subagents switch to {target}?"),
        options: vec![
            "after each child's current turn — every running child finishes on the model it is on, \
             and the change stands where its own turn ends; children spawned from now on start \
             there"
                .to_string(),
            format!(
                "at each child's next round — the call in flight and its tool calls finish, and \
                 that child's next call goes to {target}"
            ),
            format!(
                "now, in every child — each call in flight is cancelled and asked again on \
                 {target} once, and only the half answer is lost"
            ),
            "at each child's next compaction — the child writes its own summary on the model it is \
             on, and goes on there after the fold lands, so the round on the compacted base is the \
             new model's first"
                .to_string(),
            "cancel — leave the running children on the models they are on: no child is told, and \
             nothing changes for the conversation in front of you"
                .to_string(),
        ],
        because: format!(
            "the choice is this session's and every running child is told it, each at its own \
             boundary; the conversation in front of you does not move. Each child that moves pays its \
             own cache miss, re-sending its own conversation on {target}.{wall} If nobody answers by \
             the deadline, the running children switch as their turns end, as `/models {target} \
             --subagents` does"
        ),
        verbs: vec![None; 5],
        default: None,
        timeout: Some(WHEN_PATIENCE),
    }
}

/// The card: the four moments and the cancel, each with what it costs, said once. The cache sentence
/// is the card's own, since every choice pays it; the wall's is per choice, since when the fold
/// happens differs.
pub(crate) fn the_question(target: &str, window: Option<u64>, facts: &SwitchFacts) -> Question {
    let wall = |when: SwitchWhen| match window {
        Some(w) if over_the_window(facts.tokens, facts.headroom, w) => format!(
            "; the conversation is {} tokens against {target}'s {w}-token window, so {}",
            facts.tokens,
            match when {
                SwitchWhen::TurnEnd => "the next turn compacts first",
                SwitchWhen::NextRound | SwitchWhen::Now => {
                    "the turn stops at the wall and compacts before it goes on there"
                }
                // The fold this moment waits for and the fold the wall is coming to are one fold.
                SwitchWhen::OnCompaction => {
                    "the fold it waits for is that next turn's, and it stands where that lands"
                }
            }
        ),
        _ => String::new(),
    };
    let now = &facts.now;
    let now_row = match facts.local {
        // The engine's own rule for an interrupted local round: what it wrote is kept.
        true => "now, abort the current call - it is cancelled at its next frame, the half answer it \
                  had written stays as an interrupted row, and the turn ends there with the switch made"
            .to_string(),
        false => format!(
            "now, abort the current call - it is cancelled at its next token and asked again on \
             {target} once; only the half answer is lost"
        ),
    };
    Question {
        text: format!("when should this session switch to {target}?"),
        options: vec![
            format!(
                "after the current turn - this one finishes on {now}{}",
                wall(SwitchWhen::TurnEnd)
            ),
            format!(
                "at the next round - the call in flight and its tool calls finish on {now}, and \
                 the next call goes to {target}{}",
                wall(SwitchWhen::NextRound)
            ),
            format!("{now_row}{}", wall(SwitchWhen::Now)),
            format!(
                "on compaction - {now} writes the summary of this conversation, and the switch \
                 stands right after the fold lands, so {target}'s first request is the round on the \
                 compacted base{}",
                wall(SwitchWhen::OnCompaction)
            ),
            format!(
                "cancel - stay on {now}: the switch is dropped, no turn goes to {target}, and \
                 nothing else changes"
            ),
        ],
        because: format!(
            "a turn is in flight on {now}, and the cache is not reused: about {} tokens are sent \
             again on {target}. If nobody answers by the deadline, the switch waits for the turn \
             to end, as `/models {target}` always has",
            facts.tokens
        ),
        // None of these options carries an operator verb: the answer is a moment or the cancel, and
        // both are this session's own act. That an agent's seat may not CANCEL is refused where the
        // cancel is taken, not by a verb it does not have.
        verbs: vec![None; 5],
        default: None,
        timeout: Some(WHEN_PATIENCE),
    }
}

/// The card between turns: the two moments that exist when nothing is in flight, and the cancel.
/// Its first row carries the number the question is really about - the next turn's request goes to a
/// door with nothing cached for this conversation - because that is what makes the other row worth
/// waiting for: a fold asks the smaller question instead. Neither row interrupts anything.
pub(crate) fn between_turns_question(
    target: &str,
    window: Option<u64>,
    facts: &SwitchFacts,
) -> Question {
    let wall = |when: SwitchWhen| match window {
        Some(w) if over_the_window(facts.tokens, facts.headroom, w) => format!(
            "; the conversation is {} tokens against {target}'s {w}-token window, so {}",
            facts.tokens,
            match when {
                SwitchWhen::TurnEnd => "the next turn compacts first",
                // The fold this moment waits for and the fold the wall is coming to are one fold.
                SwitchWhen::OnCompaction => {
                    "the fold it waits for is that next turn's, and it stands where that lands"
                }
                _ => "",
            }
        ),
        _ => String::new(),
    };
    let now = &facts.now;
    let cold = crate::context_claim::grouped(facts.tokens);
    Question {
        text: format!("when should this session switch to {target}?"),
        options: vec![
            format!(
                "on the next turn - about {cold} tokens go cold: that turn is {target}'s first \
                 request here, so the whole conversation is sent to it with nothing cached{}",
                wall(SwitchWhen::TurnEnd)
            ),
            format!(
                "after the next compaction - {now} writes the summary of this conversation as it \
                 stands, and the switch stands right after the fold lands, so {target}'s first \
                 request is the round on the compacted base{}",
                wall(SwitchWhen::OnCompaction)
            ),
            format!(
                "cancel - stay on {now}: no switch is made, no turn goes to {target}, and nothing \
                 else changes"
            ),
        ],
        because: format!(
            "no turn is in flight, so nothing is interrupted either way: the difference is how much \
             of this conversation reaches {target} before it is cached there. About {cold} tokens \
             are sent again on the next turn; the fold's row sends the summary instead. If nobody \
             answers by the deadline, the switch is made now, as `/models {target}` always has",
        ),
        // No operator verb on any row: a moment and a cancel are this session's own act, as on the
        // card a running turn poses.
        verbs: vec![None; 3],
        default: None,
        timeout: Some(WHEN_PATIENCE),
    }
}

/// What a plain `/models NAME` taken between turns was answered with. The card is posed on its own
/// thread, so the door that poses it is already done with the line; the answer comes back through
/// [`Harness::the_asked_switch_between_turns`], the door the same card's answer always took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BetweenTurns {
    /// The card is up. These are the words the line is answered with.
    Asked(String),
    /// A card was wanted and refused - the line changed nothing, and this says why.
    Refused(String),
    /// Not a line to ask about: the plain switch answers it, as it always has.
    Plain,
}

/// How the turn came on a switch it reads: the words differ, the act does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadAs {
    /// At a boundary, with no call in flight: `now` and `next-round` are the next call.
    Boundary,
    /// The call in flight was cancelled for it, and nothing of it was committed.
    Cancelled,
}

impl Harness {
    /// Note the facts the next "when to switch?" card is priced from: a round's start, and the
    /// turn's, so a card posed before any round still knows what it prices.
    pub(crate) fn note_switch_facts(&self) {
        let len = self.session.ledger.len() as u64;
        self.switch_ask.note(SwitchFacts {
            tokens: self.wall_count(len),
            headroom: self.cfg.headroom(),
            now: self.model_name(),
            local: self.provider.is_none(),
        });
    }

    /// A plain `/models NAME` taken while no turn is in flight: ask WHEN instead of switching at
    /// once. The next turn goes to a door with nothing cached while the next fold asks a smaller
    /// question - a choice for the person at the head.
    ///
    /// `from_a_person` is the caller's reading of who sent the line, because only the door knows.
    /// A card is put to a person; a program's line (`leticode_model`, a parent's forward) names its
    /// own moment and switches at once, or the program would be left facing its own question.
    ///
    /// [`BetweenTurns::Plain`] is the answer for every line the card cannot carry - a `--subagents`
    /// scope, a choice the one rule refuses, a switch already waiting, a seat nobody is at - and
    /// the line is answered as a plain switch.
    pub(crate) fn ask_when_between_turns(&self, line: &str, from_a_person: bool) -> BetweenTurns {
        // A line that already carries a MOMENT word is not a question: the moment IS its answer.
        let parsed = crate::slash::Slash::parse(line);
        // An engine change has no moment to choose between turns, and the resolver below reads
        // `claude` as the metered API.
        if parsed.onto_claude() {
            return BetweenTurns::Plain;
        }
        let crate::slash::Slash::ModelsSet { when, .. } = parsed else {
            return BetweenTurns::Plain;
        };
        if !matches!(
            when,
            crate::slash::ModelsWhen::Unasked | crate::slash::ModelsWhen::Ask
        ) {
            return BetweenTurns::Plain;
        }
        let Ok((_choice, target, subagents)) =
            resolve_line(line, self.cfg.providers_file.as_deref())
        else {
            return BetweenTurns::Plain;
        };
        if !from_a_person {
            return BetweenTurns::Plain;
        }
        if subagents
            || self.pending_switch.is_some()
            || !crate::answers::a_person_can_answer(&self.hub)
        {
            return BetweenTurns::Plain;
        }
        // The card prices the next turn off this conversation's own count, which a turn notes at its
        // start; between turns there is no turn to do it, so the door reads the same facts.
        self.note_switch_facts();
        match self.switch_ask.ask_when(&self.hub, line.to_string(), true) {
            Ok(()) => BetweenTurns::Asked(format!(
                "the switch to {target} is not made yet: a card is asking you when it should take, \
                 and it waits there for {}s. Nobody answering makes the switch at once, as `/models \
                 {target}` always has",
                WHEN_PATIENCE.as_secs()
            )),
            Err(why) => BetweenTurns::Refused(why),
        }
    }

    /// The card's CANCEL, taken and acted on, before any door reads the answer as a moment. A
    /// cancel is not a `SwitchWhen` and [`SwitchAsk::resolve`] refuses one on purpose, so a door
    /// that reads the answer without asking for the cancel first reads it as "nothing waiting" and
    /// the switch lives for ever. `true` means the answer WAS the cancel and it has been carried
    /// out; anything else the cell holds is left untouched for `resolve`.
    pub(crate) fn the_switch_was_cancelled(&mut self) -> bool {
        let Some((target, by)) = self.switch_ask.take_cancel() else {
            return false;
        };
        // The `ask` moment pre-pends the switch before the card goes up, so there is normally a
        // record to call off. A fold or a turn that got there first leaves nothing, and that is
        // said rather than left silent: the head drew a card and an answer, and it is owed a line.
        if self
            .call_off_the_pending_switch(&format!("the switch card's cancel was chosen by {by}"))
            .is_none()
        {
            // A line the card answered over was kept by the poll: called off with it.
            self.switch_not_carried_out(None, "called off: the switch card's cancel was chosen");
            self.hub.warn(
                "model_switch_pending",
                format!(
                    "the switch to {target} is called off by {by} - nothing was waiting for it any \
                     more, so turns stay on {}",
                    self.model_name()
                ),
            );
        }
        self.switch_ask.stand_down();
        true
    }

    /// The switch asked for or promoted while this turn ran, read where the turn can act on it:
    /// a `turn-end` answer is recorded for the turn's end, and any other is applied here and now,
    /// said once. `Ok(false)` with nothing waiting.
    pub(crate) fn read_the_asked_switch(&mut self, how: ReadAs) -> Result<bool, HarnessError> {
        if self.the_switch_was_cancelled() {
            return Ok(true);
        }
        let Some(read) = self.switch_ask.resolve() else {
            return Ok(false);
        };
        let asked = match read {
            Ok(asked) => asked,
            Err(why) => {
                self.switch_not_carried_out(None, &format!("not applied: {why}"));
                self.hub.warn("model_switch_not_applied", why);
                return Ok(false);
            }
        };
        self.switch_ask.stand_down();
        if asked.subagents {
            return Ok(self.apply_the_asked_children_switch(asked));
        }
        if matches!(asked.when, SwitchWhen::TurnEnd | SwitchWhen::OnCompaction) {
            // Both moments are "not this boundary": a turn's end and a fold are each later than the
            // round the answer is read at, so neither is made here. `pend_switch_at` keeps the
            // moment, which is what decides which of the two doors takes it.
            let said = self.switch_ask.take_line_warned(&asked.target, asked.when);
            self.pend_switch_at_said(asked.choice, asked.target, asked.when, !said);
            return Ok(true);
        }
        let target = asked.target.clone();
        // A switch already waiting for another moment is PROMOTED, and said once, here.
        let mut promoted = match self.pending_switch.take() {
            Some(gone) if gone.model == target && gone.when != asked.when => format!(
                "the switch to {target} is promoted from {} to {}; ",
                gone.when.word(),
                asked.when.word()
            ),
            Some(gone) if gone.model == target => String::new(),
            Some(gone) => format!("it replaces the switch to {}; ", gone.model),
            None => String::new(),
        };
        if promoted.is_empty()
            && matches!(how, ReadAs::Boundary | ReadAs::Cancelled)
            && let Some(open) = self.switch_ask.take_promoted()
            && open == target
        {
            promoted = format!(
                "the switch to {target} is promoted from turn-end to {}; ",
                asked.when.word()
            );
        }
        let said = match how {
            ReadAs::Cancelled => format!(
                "the call in flight was cancelled for the switch to {target}, chosen by {}, and its \
                 half answer is dropped; this round is asked again there",
                asked.by
            ),
            ReadAs::Boundary if asked.when == SwitchWhen::Now => format!(
                "nothing was in flight to cancel, so the switch to {target} stands here, chosen by {}",
                asked.by
            ),
            ReadAs::Boundary => format!(
                "the call in flight and its tool calls are done, so the switch to {target} stands, \
                 chosen by {}",
                asked.by
            ),
        };
        self.apply_a_pending_switch(
            PendingSwitch::at(asked.choice, asked.target, asked.when),
            &format!("{promoted}{said}"),
            "for the moment this switch asked for",
        );
        Ok(true)
    }

    /// The answer a card gave about this session's SUBAGENTS: the choice recorded and the running
    /// children told, with the moment's word forwarded to each. This session's own model does not
    /// move, so nothing here pends a switch for it.
    pub(crate) fn apply_the_asked_children_switch(&mut self, asked: AskedSwitch) -> bool {
        let target = match asked.target.as_str() {
            crate::slash::INHERIT => None,
            other => Some(other.to_string()),
        };
        let reply = self.apply_subagents_model_choice(target, Some(asked.when), Vec::new());
        let code = if reply.ok { "slash" } else { "slash_refused" };
        // The line the head typed, as it would have typed it: the moment's word only when it has one.
        let word = match asked.when.word() {
            "" => String::new(),
            w => format!(" {w}"),
        };
        self.hub.warn(
            code,
            format!(
                "/models {}{word} --subagents\n{}",
                asked.target,
                reply.lines.join("\n")
            ),
        );
        true
    }

    /// The local path's `now`: the engine kept the half answer and the turn ends with it, as any
    /// interrupt does. The switch is recorded for that end and the cancel is said once.
    pub(crate) fn the_call_was_kept_for_a_switch(&mut self) {
        if self.the_switch_was_cancelled() {
            return;
        }
        let Some(Ok(asked)) = self.switch_ask.resolve() else {
            return;
        };
        self.switch_ask.stand_down();
        // The children's scope never raises this cancel, so a line that reached here is the
        // conversation's - but an answer that IS the children's is forwarded all the same rather
        // than applied to a session it was not about.
        if asked.subagents {
            self.apply_the_asked_children_switch(asked);
            return;
        }
        self.hub.warn(
            "model_switch_cancelled",
            format!(
                "the call in flight on {} was cancelled for the switch to {}, chosen by {}; its \
                 half answer is kept as an interrupted row and the turn ends there",
                self.model_name(),
                asked.target,
                asked.by
            ),
        );
        self.pending_switch = Some(PendingSwitch::at(
            asked.choice,
            asked.target,
            SwitchWhen::Now,
        ));
    }

    /// A switch answered between turns: nothing is in flight, so it is made now through the door
    /// a typed line takes, and said the way that door says it.
    pub(crate) fn the_asked_switch_between_turns(&mut self) {
        if self.the_switch_was_cancelled() {
            return;
        }
        let Some(read) = self.switch_ask.resolve() else {
            return;
        };
        self.switch_ask.stand_down();
        let echo = match &read {
            Ok(asked) => format!("models {}", asked.target),
            Err(_) => "models".into(),
        };
        let reply = match read {
            Ok(asked) if asked.subagents => {
                let target = match asked.target.as_str() {
                    crate::slash::INHERIT => None,
                    other => Some(other.to_string()),
                };
                let mut reply =
                    self.apply_subagents_model_choice(target, Some(asked.when), Vec::new());
                reply.lines.insert(
                    0,
                    format!(
                        "the turn had ended before the switch to {} was chosen, so the running \
                         children were told now",
                        asked.target
                    ),
                );
                reply
            }
            Ok(asked) if asked.when == SwitchWhen::OnCompaction => {
                // Between turns is when every OTHER moment is made - but a fold is not a turn, and
                // a turn that ended is not one either. The switch stands for the next fold, and the
                // line says so in the same words the pending line draws later.
                let said = self.pend_switch_at(asked.choice, asked.target, asked.when);
                crate::slash::SlashReply {
                    lines: vec![format!(
                        "the turn had ended before the switch was chosen, so it is not made now: {said}"
                    )],
                    ok: true,
                }
            }
            Ok(asked) => {
                let choice = match asked.choice {
                    Some(pc) => crate::slash::ModelChoice::Metered(pc),
                    None => crate::slash::ModelChoice::OwnServer,
                };
                let mut reply = self.apply_model_choice(choice, Vec::new());
                reply.lines.insert(
                    0,
                    format!(
                        "the turn had ended before the switch to {} was chosen, so it is made now",
                        asked.target
                    ),
                );
                reply
            }
            Err(why) => crate::slash::SlashReply {
                lines: vec![why],
                ok: false,
            },
        };
        let (code, detail) = reply.warning(&echo);
        self.hub.warn(code, detail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each choice says its own cost once, and the wall's is said only when the conversation is
    /// over the target's window - by the rule the switch's own report uses.
    #[test]
    fn the_card_prices_each_choice_once() {
        let facts = SwitchFacts {
            tokens: 30_000,
            headroom: 2_048,
            now: "glm/glm-5.4".into(),
            local: false,
        };
        let q = the_question("deepseek/deepseek-flash", Some(128_000), &facts);
        assert_eq!(q.options.len(), 5);
        assert!(
            q.options[0].starts_with("after the current turn - this one finishes on glm/glm-5.4")
        );
        assert!(q.options[1].contains("the next call goes to deepseek/deepseek-flash"));
        assert!(q.options[2].contains("asked again on deepseek/deepseek-flash once"));
        // The fold's row says which model writes the summary - the one the session is ON - and that
        // the new door's first request is the round on the compacted base.
        assert!(
            q.options[3].starts_with("on compaction - glm/glm-5.4 writes the summary")
                && q.options[3]
                    .contains("deepseek/deepseek-flash's first request is the round on "),
            "{}",
            q.options[3]
        );
        assert!(
            q.options[4].starts_with("cancel - stay on glm/glm-5.4")
                && q.options[4].contains("no turn goes to deepseek/deepseek-flash"),
            "{}",
            q.options[4]
        );
        assert!(
            !q.options[0].contains("window"),
            "under the window, no wall is claimed: {}",
            q.options[0]
        );
        // The cache sentence is on the card once, and names the real count.
        assert_eq!(q.because.matches("cache is not reused").count(), 1);
        assert!(q.because.contains("about 30000 tokens"), "{}", q.because);

        let over = the_question("deepseek/deepseek-flash", Some(26_000), &facts);
        assert!(
            over.options[0].ends_with("so the next turn compacts first"),
            "{}",
            over.options[0]
        );
        assert!(
            over.options[2]
                .ends_with("so the turn stops at the wall and compacts before it goes on there"),
            "{}",
            over.options[2]
        );
        // Over the wall, the fold the moment waits for and the fold the wall brings are ONE fold -
        // so the row says where it lands rather than promising a second compaction.
        assert!(
            over.options[3].ends_with(
                "so the fold it waits for is that next turn's, and it stands where that lands"
            ),
            "{}",
            over.options[3]
        );
    }

    /// The cancel is the row AFTER the moments the card offers, and it is read BEFORE them: the
    /// words that mean it also carry the word `now`, and an index that names no offered moment
    /// would otherwise be taken for "nobody chose".
    #[test]
    fn the_cancel_row_is_read_before_the_moments() {
        let a = |option: Option<usize>, free: &str| QuestionAnswer {
            option,
            note: None,
            free: (!free.is_empty()).then(|| free.to_string()),
            abstain: false,
        };
        // The mid-turn card's cancel is the row after its four moments.
        let cancel_at = MID_TURN_MOMENTS.len();
        assert!(cancelled(&a(Some(cancel_at), ""), cancel_at));
        // The words a person types, in the order they are tested: `stay` and `no switch` win over
        // the `now` that rides along with them.
        assert!(cancelled(&a(None, "cancel the switch"), cancel_at));
        assert!(cancelled(&a(None, "stay on it for now"), cancel_at));
        assert!(cancelled(&a(None, "no switch, thanks"), cancel_at));
        // A moment's own words are not a cancel, and an abstention is not one either.
        assert!(!cancelled(&a(None, "switch now"), cancel_at));
        assert!(!cancelled(&a(Some(2), ""), cancel_at));
        let abstained = QuestionAnswer {
            option: Some(cancel_at),
            note: None,
            free: None,
            abstain: true,
        };
        assert!(
            !cancelled(&abstained, cancel_at),
            "an abstention is no cancel"
        );
    }

    /// A cancel is not a switch: `resolve` answers `None` for it so no door applies one, and only
    /// `take_cancel` removes it - and takes nothing else, which is what lets every door ask for it
    /// first without eating a moment that was chosen instead.
    #[test]
    fn a_cancel_is_not_a_moment_and_only_take_cancel_moves_it() {
        let ask = SwitchAsk::new(
            Arc::new(std::sync::Mutex::new(None)),
            Bell::new(),
            "s".into(),
            None,
            None,
            letibot_sessionlog::registry::Registry::new(),
        );
        *ask.lock() = Some(Asked::Cancelled {
            target: "deepseek/deepseek-flash".into(),
            by: "dead".into(),
        });
        assert!(
            ask.resolve().is_none(),
            "a cancel is not an answer to apply"
        );
        assert!(
            matches!(*ask.lock(), Some(Asked::Cancelled { .. })),
            "resolve leaves the cancel for the door that takes it by name"
        );
        let (target, by) = ask.take_cancel().expect("the cancel is taken");
        assert_eq!(target, "deepseek/deepseek-flash");
        assert_eq!(by, "dead");
        assert!(ask.lock().is_none());
        // And a moment is not a cancel: it is left exactly where it was.
        *ask.lock() = Some(Asked::Answered {
            choice: None,
            target: "local".into(),
            when: SwitchWhen::NextRound,
            by: "dead".into(),
            subagents: false,
        });
        assert!(ask.take_cancel().is_none());
        assert!(
            matches!(*ask.lock(), Some(Asked::Answered { .. })),
            "asking for a cancel costs the answer that was given"
        );
        assert!(ask.resolve().is_some(), "and it is still there to read");
    }

    /// A local server keeps an interrupted round's half answer, and the card says so rather than
    /// promising the cloud path's discard.
    #[test]
    fn a_local_now_keeps_its_half_answer_on_the_card() {
        let facts = SwitchFacts {
            tokens: 1,
            headroom: 0,
            now: "local".into(),
            local: true,
        };
        let q = the_question("deepseek/deepseek-flash", None, &facts);
        assert!(
            q.options[2].contains("stays as an interrupted row"),
            "{}",
            q.options[2]
        );
        assert!(!q.options[2].contains("asked again"), "{}", q.options[2]);
    }

    /// The between-turns card's rows: the next turn's price in tokens a reader can count, the fold
    /// that asks the smaller question instead, and a cancel that says nothing changes. There is no
    /// `now` row, because with no turn in flight there is nothing to interrupt.
    #[test]
    fn the_between_turns_card_prices_the_next_turn_and_offers_the_cancel() {
        let facts = SwitchFacts {
            tokens: 160_000,
            headroom: 0,
            now: "deepseek/deepseek-chat".into(),
            local: false,
        };
        let q = between_turns_question("glm/glm-4.6", None, &facts);
        assert_eq!(q.options.len(), BETWEEN_TURNS_MOMENTS.len() + 1);
        assert!(
            q.options[0].contains("about 160,000 tokens go cold"),
            "the next turn's row carries the count the reader can count: {}",
            q.options[0]
        );
        assert!(
            q.options[1].contains("after the next compaction"),
            "{}",
            q.options[1]
        );
        assert!(
            q.options[2].starts_with("cancel - stay on deepseek/deepseek-chat"),
            "the last row is the cancel, in the model's own name: {}",
            q.options[2]
        );
        assert!(q.because.contains("160,000 tokens"), "{}", q.because);
        assert!(q.timeout.is_some(), "a card nobody answers must end");
    }

    /// An answer chooses by option, or by a word among the moments; anything else is no choice. The
    /// index is read off the moments THAT card offered, and a word naming one the card did not offer
    /// means the sooner one it did.
    #[test]
    fn an_answer_names_its_moment() {
        let a = |option: Option<usize>, free: &str| QuestionAnswer {
            option,
            note: None,
            free: (!free.is_empty()).then(|| free.to_string()),
            abstain: false,
        };
        assert_eq!(
            chosen(&a(Some(2), ""), &MID_TURN_MOMENTS),
            Some(SwitchWhen::Now)
        );
        assert_eq!(
            chosen(&a(Some(3), ""), &MID_TURN_MOMENTS),
            Some(SwitchWhen::OnCompaction)
        );
        assert_eq!(chosen(&a(Some(7), ""), &MID_TURN_MOMENTS), None);
        assert_eq!(
            chosen(&a(None, "switch now"), &MID_TURN_MOMENTS),
            Some(SwitchWhen::Now)
        );
        assert_eq!(
            chosen(&a(None, "at the next round"), &MID_TURN_MOMENTS),
            Some(SwitchWhen::NextRound)
        );
        assert_eq!(
            chosen(&a(None, "when it next compacts"), &MID_TURN_MOMENTS),
            Some(SwitchWhen::OnCompaction)
        );
        assert_eq!(chosen(&a(None, ""), &MID_TURN_MOMENTS), None);
        // The between-turns card's two rows, and the word that names a moment it has no row for.
        assert_eq!(
            chosen(&a(Some(0), ""), &BETWEEN_TURNS_MOMENTS),
            Some(SwitchWhen::TurnEnd)
        );
        assert_eq!(
            chosen(&a(Some(1), ""), &BETWEEN_TURNS_MOMENTS),
            Some(SwitchWhen::OnCompaction)
        );
        assert_eq!(
            chosen(&a(Some(2), ""), &BETWEEN_TURNS_MOMENTS),
            None,
            "the row after the two is the cancel, not a moment"
        );
        assert_eq!(
            chosen(&a(None, "switch now"), &BETWEEN_TURNS_MOMENTS),
            Some(SwitchWhen::TurnEnd),
            "with no round to wait for, `now` is the next turn the card offers"
        );
    }

    /// A questioner that records the card it was handed and answers the middle option. The ask door
    /// returns at once, so a test can read what the operator WOULD have been shown.
    struct CardRack(std::sync::Mutex<Vec<String>>);

    impl letibot_tools::builtins::intent::Questioner for CardRack {
        fn ask(
            &self,
            q: &letibot_tools::builtins::intent::Question,
        ) -> Result<(QuestionAnswer, String), AskError> {
            // What a reader would see: the question, its rows, and the line under them.
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!(
                    "{}\n{}\n{}",
                    q.text,
                    q.options.join("\n"),
                    q.because
                ));
            Ok((
                QuestionAnswer {
                    option: Some(1),
                    note: None,
                    free: None,
                    abstain: false,
                },
                "dead".into(),
            ))
        }

        fn describe(&self) -> String {
            "a test".into()
        }
    }

    /// THE CARD IS THE SCOPE'S. A running turn notes its facts at the start of every turn, so every
    /// `when` a turn asks - the only door that sends one - arrives with `facts` set. Choosing the card
    /// by the facts posed the CONVERSATION's question (this conversation's token count, rows promising
    /// that this session finishes on the model) for a line that moves the CHILDREN and leaves this
    /// session where it is.
    #[test]
    fn the_card_asks_whose_switch_it_is_and_never_borrows_the_other_scopes_numbers() {
        let asker = Arc::new(CardRack(std::sync::Mutex::new(Vec::new())));
        let the_card = |line: &str, subagents: bool, facts: Option<SwitchFacts>| -> String {
            let ask = Arc::new(SwitchAsk::new(
                Arc::new(std::sync::Mutex::new(Some(
                    asker.clone() as Arc<dyn letibot_tools::builtins::intent::Questioner>
                ))),
                Bell::new(),
                "s".into(),
                None,
                None,
                letibot_sessionlog::registry::Registry::new(),
            ));
            if let Some(facts) = facts {
                ask.note(facts);
            }
            the_ask(ask.clone(), Hub::new("s"), line.to_string(), false);
            // What the answer left for the turn: the scope it was about, and the moment chosen.
            match ask.cell.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(Asked::Answered {
                    subagents: scope,
                    when,
                    ..
                }) => {
                    assert_eq!(*scope, subagents, "{line}: the scope of the answer");
                    assert_eq!(*when, SwitchWhen::NextRound, "{line}");
                }
                other => panic!("{line}: the cell holds an answer, not {other:?}"),
            }
            asker
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last()
                .cloned()
                .unwrap_or_default()
        };
        let facts = || SwitchFacts {
            tokens: 30_000,
            headroom: 2_048,
            now: "glm/glm-5.4".into(),
            local: false,
        };

        // The children's scope, with the facts a running turn has always noted.
        // `local` as the target: a card is priced before any key is asked for, so the test needs a
        // name this box can resolve with no credential.
        let children = the_card("models local --subagents when", true, Some(facts()));
        assert!(
            children.contains("when should this session's subagents switch to"),
            "THE DEFECT: the conversation's card for a scope of children: {children}"
        );
        assert!(
            !children.contains("this one finishes on") && !children.contains("30000"),
            "and none of this conversation's rows or numbers: {children}"
        );
        assert!(
            children.contains("every child") && children.contains("its own boundary"),
            "the choices are the children's: {children}"
        );

        // The conversation's own scope is the card it always was.
        let mine = the_card("models local when", false, Some(facts()));
        assert!(
            mine.contains("when should this session switch to"),
            "{mine}"
        );
        assert!(mine.contains("this one finishes on glm/glm-5.4"), "{mine}");

        // And the children's scope is asked even by a turn that has measured NOTHING - which is the
        // case the old `facts`-shaped rule got right, and the only one it did.
        let unmeasured = the_card("models local --subagents when", true, None);
        assert!(
            unmeasured.contains("when should this session's subagents switch to"),
            "{unmeasured}"
        );
    }
}
