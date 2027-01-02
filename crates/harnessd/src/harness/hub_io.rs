//! The gate's two sinks and the steering source: what a denial and an admission say on the session's log, and what a running turn is handed between deltas.
//! Hub-shaped, not the harness: built at open, handed to the gate and engine.

use super::*;
use letibot_plugin::notice::Facts;

// ---------------------------------------------------------------------------
// Surfacing a denial
// ---------------------------------------------------------------------------

/// Every refusal, onto the session's own log, the moment it is decided: the operator otherwise learns
/// of a denial by noticing a task that stopped. It publishes rather than returning, because the gate
/// calls it from inside the tool path and the operator may be somewhere else entirely.
pub struct HubDenials {
    hub: Arc<Hub>,
}

impl HubDenials {
    pub fn new(hub: Arc<Hub>) -> Self {
        HubDenials { hub }
    }
}

/// Where a gate admission goes: the channel in the other direction from [`HubDenials`], and a seam
/// because an admission is not a denial and must not be drawn as one. It collects the sentence and
/// [`Harness::flush_gate_admissions`] says it at a round boundary.
pub struct HubAdmissions {
    lines: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl HubAdmissions {
    pub fn new(lines: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Self {
        HubAdmissions { lines }
    }
}

impl letibot_tools::adjudicate::AdmissionSink for HubAdmissions {
    fn admitted(&self, notice: &letibot_tools::adjudicate::AdmissionNotice) {
        // One line, and the command is the part a reader scans for. The reason is in the
        // audit row (`basis`); what a reader of the transcript needs is *which command ran
        // without me* and *which rule said so*.
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!(
                "admitted without asking — `{}` {} · inside the measured boundary ({}, \
                 {}), the row and `/gate` carry the full reason",
                notice.tool,
                notice
                    .summary
                    .trim_start_matches(&format!("`{}` ", notice.tool)),
                notice.boundary,
                notice.mode
            ));
    }
}

impl DenialSink for HubDenials {
    fn denied(&self, notice: &DenialNotice) -> Reach {
        // Read before publishing: a head that is not attached when the refusal is raised has
        // not been told, whatever it later finds in the snapshot.
        let heads = self.hub.deciding_heads().len();
        // And an ask still open is one a head that attaches is handed, so the model may be told
        // an answer given then is read. Both read here, where the refusal is decided.
        let open = !self.hub.open_ask_ids().is_empty();
        let (repeat_count, breaker_open) = match notice.repeat {
            BreakerState::Closed => (1u32, false),
            BreakerState::Repeat { consecutive } => (consecutive.max(1) as u32, false),
            BreakerState::Open { consecutive } => (consecutive.max(1) as u32, true),
        };
        self.hub.publish(SessionEvent::DenialRaised {
            request_id: notice.request_id.clone(),
            turn_id: notice.turn_id.clone(),
            call_id: notice.call_id.clone(),
            tool: notice.tool.clone(),
            summary: notice.summary.clone(),
            baseline: notice.baseline.clone(),
            by: notice.by.clone(),
            basis: notice.basis.clone(),
            tier: notice.tier.to_string(),
            outcome: notice.outcome.to_string(),
            repeat_count,
            breaker_open,
            grant: notice.grant.clone(),
        });
        match (heads, open) {
            (0, false) => Reach::Nobody,
            (0, true) => Reach::OpenAsk,
            _ => Reach::OnScreen,
        }
    }
}

// ---------------------------------------------------------------------------
// Steering
// ---------------------------------------------------------------------------

/// Steering from the head socket, the intent check, a fired monitor and a settlement: the step
/// boundary is the only place any of them can be injected, so they share one source. Provenance is
/// recorded here, because after the engine appends them they are four identical `User` items.
pub struct HubSteering {
    pub(crate) hub: Arc<Hub>,
    /// This session's plugin stack, so a wake that arrives mid-turn is offered to the same `notice_`
    /// layers the between-turns door asks. `None` in a test with no host and in a session with none.
    pub(crate) host: Option<Arc<crate::plugins::PluginHost>>,
    /// Where the speaker of each injected message is recorded. `None` in a test
    /// that only wants the head's queue.
    pub(crate) trail: Option<Arc<TrailMirror>>,
    /// Sentences this harness generated for the next step boundary: the intent diff's findings, a
    /// stalled round's steer, a claim's correction, a restart row. Each has already been through
    /// the notice door, so what is queued here is what will be said.
    pub(crate) injected: Arc<Mutex<VecDeque<String>>>,
    /// This session's monitors, when it has an exec backend.
    pub(crate) monitors: Option<Arc<Monitors>>,
    /// How many monitors had settled when this source last looked. Shared with the
    /// harness so a firing is delivered exactly once, whether it is picked up
    /// mid-turn here or between turns by [`Harness::wake`].
    pub(crate) monitor_cursor: Arc<AtomicUsize>,
    /// This session's results, delivered by the rules - the immediates at every round
    /// boundary, the held batch only past the starvation cap. `None` in a test that has no
    /// daemon behind it.
    pub(crate) deliveries: Option<Deliveries>,
    /// This session's children - the tree's downward edge. An `Interrupt` that reaches a
    /// running turn IS this session being stopped, and a supervisor stops its children before
    /// it goes (see [`HarnessTaskRunner`]). `None` in a test with no session behind it.
    pub(crate) subagents: Option<Arc<dyn letibot_tools::builtins::task::TaskRunner>>,
    /// Messages handed back by a failed turn, drained before the hub's queue so the next poll finds
    /// them first. Shared with the harness on purpose: a `HubSteering` is built per round, and one
    /// that owned them lost them when the round let go.
    pub(crate) held: Arc<Mutex<VecDeque<SteeringMessage>>>,
    /// The pending intents this session's rows deliver, by the words of the row: a `Message` taken
    /// here is appended by the ENGINE at its next boundary, whose index nobody knows now, so the
    /// harness's `Marks` match the row by what it says. Shared for `held`'s reason.
    pub(crate) claims: super::intents::Claims,
    /// An interrupt this turn took, shared with the harness the way `held` is: what the turn's
    /// ending is told, so a stop does not ring a wake of its own a moment after the operator's.
    pub(crate) stopped: Arc<AtomicBool>,
    /// Whether this round is STALLED: its model server has said nothing past the slow-notice
    /// threshold, set by the round's silence watch. A plain `/models NAME` line taken up while
    /// this is set cuts the round as `now` would; while the turn is progressing it is
    /// left for `apply_queued_model` at the attempt boundary, as it always was.
    pub(crate) stalled: Arc<AtomicBool>,
    /// Whether the session is on another model's weights - the one fact `mid_turn_switch_ok`
    /// reads, so the stalled round's pickup refuses exactly what the attempt boundary would.
    pub(crate) on_foreign_weights: bool,
    /// The unsaved buffers a prompt carried, shared with the harness for `held`'s reason: a prompt
    /// typed into a running turn carries them, and a mark its reply makes is anchored to that text.
    pub(crate) unsaved: Arc<Mutex<Vec<crate::citations::Buffer>>>,
    /// This session's board, for the one command a running turn applies to it: the
    /// operator's answer to a row's question (`CommandKind::AnswerTodo`), which reaches the model
    /// at the next step boundary rather than after the turn. `None` in a test with no board.
    pub(crate) todos: Option<Arc<TodoBoard>>,
    /// This session's own parent, if it has one: the one fact `message_from_a_session` needs to word
    /// a message correctly. A message says "your parent session" only when the sender IS this
    /// session's parent, and the between-turns door reads the same field off the config.
    pub(crate) parent: Option<String>,
    /// Whether the next poll is a step boundary, which is the only poll that may read the
    /// session's results: see [`SteeringSource::at_a_step_boundary`].
    pub(crate) at_boundary: bool,
    /// The next poll is the one before a round's request, the only poll that takes notes: there they
    /// ride a request already owed. At a round's end one would buy a finished turn another round.
    pub(crate) opening: bool,
    /// The turn is cheap: only a stop, a row's answer and passing-by room talk are taken, and
    /// the rest waits for a full turn after it.
    pub(crate) cheap: bool,
    /// The one "when to switch?" this session may have open, and the cancel its `now` raises. Shared
    /// with the harness; `None` in a fixture with no ask behind it.
    pub(crate) switch_ask: Option<Arc<SwitchAsk>>,
    /// Where a chip's picture goes so the row names it by id. `None` keeps it inline.
    pub(crate) blobs: Option<std::path::PathBuf>,
}

impl HubSteering {
    /// A sentence this source composed, through the one door (`turns::say`): a wake that arrives
    /// mid-turn is offered to the same `notice_` layer the between-turns door asks, and a kind the
    /// model is owed comes back whatever a layer answered.
    fn said(&self, facts: &Facts, text: &str) -> String {
        super::turns::say(self.host.as_deref(), &self.hub, facts, text)
            .unwrap_or_else(|| text.to_string())
    }

    pub fn new(hub: Arc<Hub>) -> Self {
        HubSteering {
            hub,
            host: None,
            trail: None,
            injected: Arc::new(Mutex::new(VecDeque::new())),
            monitors: None,
            monitor_cursor: Arc::new(AtomicUsize::new(0)),
            deliveries: None,
            subagents: None,
            held: Default::default(),
            claims: Default::default(),
            stopped: Default::default(),
            stalled: Default::default(),
            on_foreign_weights: false,
            unsaved: Default::default(),
            todos: None,
            parent: None,
            at_boundary: false,
            opening: false,
            cheap: false,
            switch_ask: None,
            blobs: None,
        }
    }
}

impl HubSteering {
    /// Whether a queued line is a PLAIN `/models NAME` or the picker's `when` asking the same
    /// question: a switch an attempt boundary takes up (`mid_turn_switch_ok`). A `--subagents`
    /// line moves the children, not this round, so it is not the stalled round's to cut.
    fn plain_switch(kind: &CommandKind, foreign: bool) -> bool {
        match kind {
            CommandKind::Slash { line } => {
                matches!(
                    crate::slash::Slash::parse(line),
                    crate::slash::Slash::ModelsSet {
                        when: crate::slash::ModelsWhen::Unasked | crate::slash::ModelsWhen::Ask,
                        subagents: false,
                        ..
                    }
                ) && crate::slash::mid_turn_switch_ok_in(line, foreign, None)
            }
            _ => false,
        }
    }

    /// Whether a queued line is `/models NAME` with a when-word the running turn acts on itself: a
    /// shortcut's moment. The question (`Ask`) is NOT taken here - it is left for the turn's own
    /// `apply_queued_model`, the one door with `&mut self` that can RECORD the moment and pose the
    /// card, so a `when` pick mid-turn is no longer dropped. The plain line is left for the
    /// same door at the next attempt, as it always was - unless the round is stalled, which
    /// [`Self::switch_asked`] takes up here. `turn-end` is taken here too, so the line is answered
    /// while the call in flight is silent rather than when it ends.
    fn asks_when(kind: &CommandKind) -> bool {
        match kind {
            CommandKind::Slash { line } => {
                let parsed = crate::slash::Slash::parse(line);
                !parsed.onto_engine()
                    && matches!(
                        parsed,
                        crate::slash::Slash::ModelsSet {
                            when: crate::slash::ModelsWhen::TurnEnd
                                | crate::slash::ModelsWhen::NextRound
                                | crate::slash::ModelsWhen::Now
                                | crate::slash::ModelsWhen::OnCompaction,
                            ..
                        }
                    )
            }
            _ => false,
        }
    }

    /// The cancel a `now` raised, the when-lines queued behind this call, and - while the round is
    /// stalled - a plain `/models` line cut for as `now` would: taken at the poll, which is
    /// the one place a running round listens while its call is in flight.
    fn switch_asked(&mut self) -> Option<SteeringMessage> {
        let ask = self.switch_ask.as_ref()?;
        if ask.take_abort() {
            ask.aborted.store(true, Ordering::SeqCst);
            return Some(SteeringMessage::urgent(SWITCH_ABORT));
        }
        while let Some(cmd) = self.hub.try_command_for_running_turn(Self::asks_when) {
            let letibot_sessionlog::hub::CommandKind::Slash { line } = &cmd.kind else {
                unreachable!("`asks_when` only hands over a slash line");
            };
            let line = line.clone();
            let crate::slash::Slash::ModelsSet { when, .. } = crate::slash::Slash::parse(&line)
            else {
                unreachable!("`asks_when` only hands over a model switch");
            };
            match SwitchWhen::of_line(when) {
                None => {
                    if let Err(why) = ask.ask_when(&self.hub, line, false) {
                        self.hub.warn("model_switch_not_asked", why);
                    }
                }
                Some(moment) => {
                    let now = ask
                        .facts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .map(|f| f.now.clone())
                        .unwrap_or_default();
                    // Resolved and its door's seats read before it is promised, so the answer is
                    // what will happen: an explicit switch always applies, and a full target door
                    // is said in it with the numbers the round will wait behind.
                    match super::switch_ask::line_to_promise(
                        &line,
                        ask.providers_file.as_deref(),
                        &now,
                        &self.hub,
                        moment,
                    ) {
                        Err(why) => {
                            self.hub.warn(
                                "slash_refused",
                                format!("/{}\n{why}", crate::slash::echo(&line)),
                            );
                        }
                        Ok(promised) => {
                            ask.stash_line(line, moment);
                            // Said now, in the pending line's own words: the turn reads the line at
                            // its next boundary, and a shortcut that answered nothing for a minute
                            // reads as a click nobody heard.
                            self.hub.warn(
                                "model_switch_pending",
                                super::models::pending_said_with(
                                    &now,
                                    &promised.target,
                                    moment,
                                    promised.full,
                                ),
                            );
                            ask.note_line_warned(&promised.target, moment);
                        }
                    }
                }
            }
        }
        // A PLAIN `/models NAME` while the round is STALLED - the model server has said
        // nothing past the slow-notice threshold, the reading the status's `stall` carries - is
        // taken up here and cut for, as `now` would: a round that never answers waits for an
        // attempt boundary that never comes. While the turn is progressing the flag is down and
        // the plain line waits for `apply_queued_model`, as it always has.
        if self.stalled.load(Ordering::SeqCst) {
            let foreign = self.on_foreign_weights;
            while let Some(cmd) = self
                .hub
                .try_command_for_running_turn(|kind| Self::plain_switch(kind, foreign))
            {
                let letibot_sessionlog::hub::CommandKind::Slash { line } = &cmd.kind else {
                    unreachable!("`plain_switch` only hands over a slash line");
                };
                let line = line.clone();
                let now = ask
                    .facts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|f| f.now.clone())
                    .unwrap_or_default();
                // Resolved and its door's seats read at pickup, not left for the round: a line
                // this turn cannot answer has to be ANSWERED here, because the stalled round is not
                // coming back to answer it.
                match super::switch_ask::line_to_promise(
                    &line,
                    ask.providers_file.as_deref(),
                    &now,
                    &self.hub,
                    SwitchWhen::Now,
                ) {
                    Err(why) => {
                        self.hub.warn(
                            "slash_refused",
                            format!("/{}\n{why}", crate::slash::echo(&line)),
                        );
                    }
                    Ok(promised) => {
                        ask.stash_line(line.clone(), SwitchWhen::Now);
                        // Answered to the asker now, in the code `leticode_model` waits on: the
                        // stash's `now` is what will make the sentence true a poll later.
                        self.hub.warn(
                            "slash",
                            format!(
                                "/{}\n{}",
                                crate::slash::echo(&line),
                                super::models::pending_said_with(
                                    &now,
                                    &promised.target,
                                    SwitchWhen::Now,
                                    promised.full
                                )
                            ),
                        );
                    }
                }
            }
        }
        None
    }
}

/// Why the engine closed the connection: the urgent message's own text, which the aborted round's
/// `Trip` carries to whoever reads the failure.
pub(crate) const SWITCH_ABORT: &str =
    "the operator switched models: this call is cancelled and asked again on the new one";

impl SteeringSource for HubSteering {
    fn try_next(&mut self) -> Option<SteeringMessage> {
        // A handed-back message comes out first, with the flags it had when it was taken: it was taken
        // before anything still in the hub's queue, so a later message cannot reorder an interrupt. It
        // is not recorded in the trail here, because `try_next` recorded it the first time it was taken.
        if let Some(m) = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
        {
            return Some(m);
        }
        // A switch the operator asked for while this call was in flight: its `now` cancels the
        // call at this poll, and its when-lines are taken up here rather than at the next attempt.
        if let Some(urgent) = self.switch_asked() {
            return Some(urgent);
        }
        // A verb the running turn will not act on now says so at once, not silence until the end.
        super::head_slash::announce_deferred_slashes(&self.hub);
        // The head first: somebody is waiting on it. Steering-scoped, so a
        // compaction queued behind this turn stays queued for the worker - see
        // [`Hub::try_steering_command`].
        let cmd = if self.cheap {
            self.hub.try_steering_command_of(|k| {
                matches!(
                    k,
                    CommandKind::Interrupt { .. } | CommandKind::AnswerTodo { .. }
                )
            })
        } else {
            self.hub.try_steering_command()
        };
        if let Some(cmd) = cmd {
            let peer = cmd.peer();
            let crid = cmd.client_request_id.clone();
            return match cmd.kind {
                CommandKind::Prompt {
                    text,
                    attachments,
                    context,
                    ..
                } => {
                    // The operator typing into a running turn: the one utterance that can authorise the action it
                    // races; an agent's line through a head never is. Chips are read here, not by the engine, which
                    // has no business opening the operator's files.
                    if let Some(t) = &self.trail {
                        let who = if peer.is_some() {
                            Speaker::Agent
                        } else {
                            Speaker::Operator
                        };
                        t.say(who, &text, Some(Instant::now()));
                    }
                    let (extra, refused) =
                        crate::attachments::parts(&attachments, self.blobs.as_deref());
                    let mut beside = None;
                    for said in &refused {
                        self.hub.warn("attachment_refused", said.clone());
                    }
                    // No workspace here, so an editor's paths ride absolute rather than relatively: a
                    // prompt typed into a live round is the one door this struct cannot shorten.
                    if let Some(c) = context.as_ref() {
                        // And the unsaved captures it carried are this turn's anchor for a mark its
                        // reply makes: filled by the same rule as the between-turns door's.
                        let held = crate::citations::buffers(c, "");
                        if !held.is_empty() {
                            self.unsaved
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .extend(held);
                        }
                        beside = crate::editor_context::text(c, "");
                    }
                    let mut words = match peer {
                        Some(from) => SteeringMessage::from_a_peer(
                            letibot_transcript::Speaker::signed(&from, &text),
                            extra,
                            from,
                        ),
                        None => SteeringMessage::operator_with(text, extra),
                    };
                    // Tagged, so the hub keeps the prompt journaled while a refused round holds it.
                    words.prompts = vec![crid.clone()];
                    // What was captured is the harness's row, read first, and the words come out of
                    // the next poll: the between-turns door's order, and never the speaker's words.
                    match beside {
                        Some(said) => {
                            if let Some(t) = &self.trail {
                                t.say(Speaker::Agent, &said, Some(Instant::now()));
                            }
                            self.held
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push_front(words);
                            Some(SteeringMessage {
                                prompts: vec![crid],
                                ..SteeringMessage::normal(said)
                            })
                        }
                        None => Some(words),
                    }
                }
                CommandKind::Interrupt { reason, by } => {
                    // The children first, then this session: the one door an interrupt reaches a turn in
                    // flight through. Nothing here waits for the children, because a stop that blocked on
                    // its subtree would hold the turn it is stopping open.
                    //
                    // The cause is the interrupt's own, carried from the door that took it: a daemon
                    // closing a session interrupts it with `daemon:close`, and the children it takes
                    // down with it are stopped by the DAEMON. None of that is read off the request id
                    // beside it - a head's own id is `h1-7` and names no door.
                    stop_children_first(
                        self.subagents.as_ref(),
                        &self.hub,
                        crate::stop_cause::into_stop_by(by),
                    );
                    // And the turn's ending is told: a session the operator stopped must not ring a wake
                    // for the results it held, which is a turn nobody asked for.
                    self.stopped.store(true, Ordering::SeqCst);
                    Some(SteeringMessage::urgent(reason))
                }
                CommandKind::Message { from, text, intent } => {
                    // A parent's live correction is an agent's utterance, so it is recorded as
                    // `Speaker::Agent`: an operator's words can authorise and be taken back, a parent's
                    // cannot. It arrives at the next round boundary, as context rather than an interrupt.
                    let said = message_from_a_session(&from, &text, self.parent.as_deref());
                    let said = self.said(&Facts::Parent { from: from.clone() }, &said);
                    if let Some(t) = &self.trail {
                        t.say(Speaker::Agent, &said, Some(Instant::now()));
                    }
                    // And when a durable intent stands behind it, the row these words become is
                    // that intent's delivery: claimed by its words, marked as it is stored.
                    if let Some(id) = intent {
                        self.claims
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push_back((said.clone(), vec![id]));
                    }
                    Some(SteeringMessage::from_a_session(said, from))
                }
                // The operator answered a row's question while the turn runs: an operator's words are
                // immediate, so the answer is applied to the board HERE and the model reads it at this
                // step boundary, as a notice that stands alone and a take-back cannot drop.
                CommandKind::AnswerTodo {
                    content,
                    question,
                    answer,
                } => {
                    let settled = match &self.todos {
                        Some(board) => {
                            crate::operator_ask::settle(board, &content, &question, &answer)
                        }
                        None => Err("this session has no board".into()),
                    };
                    match settled {
                        Ok(line) => {
                            let facts = Facts::Answer {
                                row: content.clone(),
                                question: question.clone(),
                            };
                            // The trail records the operator's own act, BEFORE any layer rewords it:
                            // a rewritten answer must not be readable as the operator authorising
                            // whatever a layer put in its place.
                            if let Some(t) = &self.trail {
                                t.say(Speaker::Operator, &line, Some(Instant::now()));
                            }
                            Some(SteeringMessage::normal(self.said(&facts, &line)))
                        }
                        Err(why) => {
                            self.hub.warn(
                                "todo_answer_refused",
                                format!("your answer on `{}` was not taken: {why}", content.trim()),
                            );
                            self.try_next()
                        }
                    }
                }
                // Nothing else here: the filter above only hands over prompts, interrupts, a
                // parent's message and an answer to a row's question, and anything else stays
                // queued for the worker.
                _ => None,
            };
        }
        // Then anything this harness queued for the boundary.
        if let Some(text) = self
            .injected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
        {
            if let Some(t) = &self.trail {
                t.say(Speaker::Agent, &text, Some(Instant::now()));
            }
            return Some(SteeringMessage::normal(text));
        }
        // And a sentence an operator's verb left for this session, which is the other half of the
        // wake a session between turns is rung with: mid-turn it is read HERE, at the boundary,
        // because a turn of its own would answer a sentence the running one has not seen yet.
        if let Some(text) = letibot_tools::late_grant::take_one_notice(&self.hub.session_id()) {
            let text = self.said(&Facts::Steer, &text);
            if let Some(t) = &self.trail {
                t.say(Speaker::Agent, &text, Some(Instant::now()));
            }
            return Some(SteeringMessage::normal(text));
        }
        // One door: the room's lines and the results together, in arrival order, so no ring arrives
        // before the line it follows. Room lines are taken at every boundary; results only at a step
        // boundary, and never into a cheap turn.
        let boundary = std::mem::take(&mut self.at_boundary);
        let notes_ride = std::mem::take(&mut self.opening);
        if let Some(d) = &self.deliveries {
            let now = d.at_round_boundary(boundary, self.cheap, notes_ride);
            if !now.is_empty() {
                d.read(&now);
                let mut said: Vec<String> = Vec::new();
                for part in &now.parts {
                    let line = match part {
                        Said::Room { seqs, text, .. } => self.said(
                            &Facts::Room {
                                items: seqs.len().max(1),
                            },
                            text,
                        ),
                        Said::Result { jobs, text, .. } => {
                            self.said(&Facts::Job { jobs: jobs.clone() }, text)
                        }
                    };
                    said.push(line);
                }
                let text = said.join("\n\n");
                if let Some(t) = &self.trail {
                    t.say(Speaker::Agent, &text, Some(Instant::now()));
                }
                return Some(SteeringMessage::normal(text));
            }
        } else {
            // A session with no watcher set has nowhere to hold a result: the room's lines are
            // taken on their own, as they were before the door existed.
            let room = if !notes_ride && crate::room::wake::only_notes(&self.hub.session_id()) {
                crate::room::wake::Taken::default()
            } else if self.cheap {
                crate::room::wake::take_if_cheap(&self.hub.session_id())
            } else {
                crate::room::wake::hold(&self.hub.session_id())
            };
            crate::room::wake::ack_through(&self.hub.session_id(), room.ack);
            if !room.is_empty() {
                let facts = Facts::Room {
                    items: room.lines.len(),
                };
                let text = self.said(&facts, &room.text().join("\n\n"));
                if let Some(t) = &self.trail {
                    t.say(Speaker::Agent, &text, Some(Instant::now()));
                }
                return Some(SteeringMessage::normal(text));
            }
        }
        // A cheap turn leaves results and firings for the wake after it, which is a full turn.
        if self.cheap {
            return None;
        }
        // Then a monitor that fired while this turn was running. Between turns the
        // same firing arrives through `Harness::wake`; the shared cursor is what
        // stops it arriving twice.
        let monitors = self.monitors.as_ref()?;
        let since = self.monitor_cursor.load(Ordering::SeqCst);
        let settled = monitors.settled_count();
        if settled <= since {
            return None;
        }
        let fired: Vec<_> = monitors.firings().into_iter().skip(since).collect();
        self.monitor_cursor.store(settled, Ordering::SeqCst);
        if fired.is_empty() {
            return None;
        }
        // A firing is immediate by the rules and recorded as one - every one, even those
        // the sentence leaves out.
        if let Some(d) = &self.deliveries {
            d.log_firings(&fired);
        }
        let text = monitor_notice(&fired)?;
        let text = self.said(&monitor_facts(&fired), &text);
        if let Some(t) = &self.trail {
            t.say(Speaker::Agent, &text, Some(Instant::now()));
        }
        // The typed door: a firing is a delivery, so the row it becomes says so.
        Some(SteeringMessage::notice(text))
    }

    /// The take-back the operator issued from a head: the hub drops the head's still-queued prompts and
    /// the engine's `Pending` drops the held text when this returns true. Both halves are one recall  -
    /// one prompt is in the hub's queue, another is already held here.
    fn try_withdraw(&mut self) -> bool {
        self.hub.try_withdraw_command()
    }

    /// Hand a message back to the source, for a turn that failed: the words go back rather than being
    /// appended, because appending on an error path advances the ledger and the prefix. No `t.say` here,
    /// because `try_next` already recorded it; the message keeps its flags, being the same value.
    fn give_back(&mut self, msgs: Vec<SteeringMessage>) {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(msgs);
    }

    /// The engine's word that the next drain is a round's boundary: the one poll that reads the
    /// session's results.
    fn at_a_step_boundary(&mut self) {
        self.at_boundary = true;
    }

    /// A cheap turn leaves the operator's line for the full turn after it, so the line cuts the
    /// cheap round rather than waiting behind its answer.
    fn a_line_waits(&mut self) -> bool {
        self.cheap && self.hub.has_queued_operator_line()
    }
}
