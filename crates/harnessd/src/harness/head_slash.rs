//! A head's slash verb answered while this session's turn is in flight.
//!
//! The court thread that normally drains the queue is inside the turn, so a verb that waits
//! there is a command nobody hears until the turn ends. These verbs need only the Harness: the
//! turn answers them at its own polls (a streamed delta, a retry wait) through this module.

use letibot_sessionlog::hub::{CommandKind, HeadCommandSink, Hub, QueuedCommand};
use std::sync::{Arc, RwLock, Weak};

use super::Harness;
use crate::harness::switch_ask::SwitchAsk;
use crate::nag_pause::NagBy;
use crate::slash::{ModelsWhen, QueueScope, QueueVerb, Slash, SlashReply};
use letibot_tools::mode::{Decider, Mode, Prereq, Seats};

impl Harness {
    /// Can this session's running turn answer `line` itself? A model switch is the other door's
    /// (`apply_queued_model`), and the daemon's own doors (flowy, gate, permissions, shadow, a
    /// command file) belong to the court thread; those wait, and say so.
    pub(crate) fn handles_slash_while_busy(line: &str) -> bool {
        !matches!(
            Slash::parse(line),
            Slash::ModelsSet { .. }
                | Slash::Retry
                | Slash::Unknown { .. }
                | Slash::FlowyStatus
                | Slash::FlowyLogin { .. }
                | Slash::FlowyLogout
                | Slash::Gate(_)
                | Slash::Permissions { .. }
                | Slash::Shadow { .. }
                | Slash::Clear { .. }
                | Slash::Prune
                | Slash::Fork(_)
        )
    }

    /// One verb `handles_slash_while_busy` accepted, answered against this harness. `None` only
    /// for an arm the predicate refused, which is a bug in the pair and not a dropped command.
    pub(crate) fn busy_slash_reply(
        &mut self,
        parsed: Slash,
        line: &str,
        by: crate::nag_pause::NagBy,
    ) -> Option<SlashReply> {
        let session_id = self.cfg.session_id.clone();
        let reply = match parsed {
            Slash::Help(h) => SlashReply {
                lines: vec![h],
                ok: false,
            },
            Slash::Mcp(verb) => self.mcp_verb(&verb),
            Slash::Queue(verb) => {
                return Some(self.busy_queue_reply(session_id.as_str(), QueueScope::Here, verb));
            }
            Slash::QueueIn { scope, verb } => {
                return Some(self.busy_queue_reply(session_id.as_str(), scope, verb));
            }
            Slash::AutoCompact { on } => {
                let line = if on {
                    self.rearm_auto_compact()
                } else {
                    format!(
                        "automatic compaction {}; wall: {}",
                        if self.cfg.auto_compact { "on" } else { "off" },
                        self.wall().row(&self.token_unit())
                    )
                };
                SlashReply {
                    lines: vec![line],
                    ok: true,
                }
            }
            Slash::Supervise { want, at } => {
                let mut lines = Vec::new();
                if let Some(addr) = at {
                    let ep = match letibot_turn::Endpoint::parse(&addr) {
                        Ok(e) => e,
                        Err(why) => {
                            return Some(SlashReply {
                                lines: vec![why],
                                ok: false,
                            });
                        }
                    };
                    match self.attach_oracle(ep) {
                        Ok(line) => lines.push(line),
                        Err(why) => {
                            return Some(SlashReply {
                                lines: vec![why],
                                ok: false,
                            });
                        }
                    }
                }
                match want {
                    None => SlashReply {
                        lines: vec![if self.supervising() {
                            "supervised: the guard model answers every gated call \
                             before you do, and both verdicts land on the corpus row"
                                .into()
                        } else {
                            "not supervised: calls ask whoever the mode says, and no \
                             model verdict is recorded. `/supervise` turns it on."
                                .into()
                        }],
                        ok: true,
                    },
                    Some(on) => match self.set_supervision(on) {
                        Ok(line) => {
                            lines.push(line);
                            SlashReply { lines, ok: true }
                        }
                        Err(why) => {
                            lines.push(why);
                            SlashReply { lines, ok: false }
                        }
                    },
                }
            }
            Slash::Nag(verb) => self.nag_verb(verb, by),
            Slash::Listen(words) => self.listen_verb(&words),
            Slash::Subagents(want) => self.subagents_cap_verb(want, by),
            // The gate takes this verb while a turn runs, so without this arm the line was
            // consumed and dropped: no answer and no exposure mark until the turn ended.
            Slash::RemoteControl(want) => self.remote_control_verb(want, by),
            // Which queue this session's requests join. Read at every request, so a head that sets
            // it needs the answer now, not at the end of the turn.
            Slash::Priority(want) => self.priority_verb(want, by),
            Slash::LoginChat(want) => self.login_chat_verb(want, by),
            Slash::LogoutChat { label } => self.logout_chat_verb(&label, by),
            Slash::DefaultModel(want) => crate::slash::default_model(want.as_deref(), None),
            Slash::LogLevel { filter, persist } => {
                crate::slash::log_level(filter.as_deref(), persist)
            }
            Slash::Effort(want) => self.set_effort(want.as_deref()),
            Slash::Tools => SlashReply {
                lines: self.tools_lines(),
                ok: true,
            },
            Slash::Boundary => SlashReply {
                lines: self.boundary_lines(),
                ok: true,
            },
            Slash::Note { accept, row } => self.answer_note_proposal(accept, row),
            Slash::MonitorRetire(name) => self.retire_monitor_for_operator(&name),
            Slash::JobKill(job) => self.kill_job_for_operator(&job),
            Slash::Job { job, offset } => match job {
                None => SlashReply {
                    lines: self.job_lines(),
                    ok: true,
                },
                Some(j) => match self.job_output(&j, offset, crate::harness::JOB_OUTPUT_WINDOW) {
                    Ok(lines) => SlashReply { lines, ok: true },
                    Err(e) => SlashReply {
                        lines: vec![e],
                        ok: false,
                    },
                },
            },
            Slash::Models => self.models_listing_reply(),
            Slash::ModelsCancel => {
                match self.call_off_the_pending_switch("the status row's `cancel` was clicked") {
                    Some(said) => SlashReply {
                        lines: vec![said],
                        ok: true,
                    },
                    None => SlashReply {
                        lines: vec![
                            "no switch is waiting for its moment, so there is nothing to call off. \
                             `/models` lists the doors."
                                .into(),
                        ],
                        ok: false,
                    },
                }
            }
            _ => {
                let _ = line;
                return None;
            }
        };
        Some(reply)
    }

    /// The merge queue's person-verbs, from a running turn's poll.
    fn busy_queue_reply(
        &mut self,
        session_id: &str,
        scope: QueueScope,
        verb: QueueVerb,
    ) -> SlashReply {
        let scopes = match (&verb, &scope) {
            (QueueVerb::Regate { .. }, _) => vec![None],
            _ => match self.queue_scopes(&scope) {
                Ok(r) => r,
                Err(why) => {
                    return SlashReply {
                        lines: vec![why],
                        ok: false,
                    };
                }
            },
        };
        let entry_id = match &verb {
            QueueVerb::Restart { entry }
            | QueueVerb::Approve { entry }
            | QueueVerb::Veto { entry, .. }
            | QueueVerb::Rm { entry } => Some(entry.clone()),
            QueueVerb::Reset { entry } | QueueVerb::Clean { entry } => entry.clone(),
            QueueVerb::Regate { .. } => None,
        };
        if entry_id.is_none() && scopes.len() > 1 {
            let mut lines = Vec::new();
            let mut ok = true;
            for s in &scopes {
                let said = match &verb {
                    QueueVerb::Reset { .. } => self.reset_reviews(None, s.as_deref()),
                    QueueVerb::Clean { .. } => self.clean_entries(None, s.as_deref()),
                    _ => continue,
                };
                match said {
                    Ok(l) => lines.push(l),
                    Err(e) => {
                        ok = false;
                        lines.push(e);
                    }
                }
            }
            return SlashReply { lines, ok };
        }
        let repo = match &entry_id {
            Some(id) => self.queue_scope_of_row(&scopes, id),
            None => scopes.first().cloned().flatten(),
        };
        let repo = repo.as_deref();
        let said = match verb {
            QueueVerb::Restart { entry } => self.restart_review(&entry, repo),
            QueueVerb::Approve { entry } => self.approve_review(&entry, session_id, repo),
            QueueVerb::Veto { entry, why } => self.veto_review(&entry, &why, repo),
            QueueVerb::Rm { entry } => self.remove_merge_entry(&entry, repo),
            QueueVerb::Reset { entry } => self.reset_reviews(entry.as_deref(), repo),
            QueueVerb::Clean { entry } => self.clean_entries(entry.as_deref(), repo),
            QueueVerb::Regate { repository, target } => match (&scope, repository) {
                (QueueScope::All, None) => Err(
                    "`/queue all regate` names no one repository to gate; `/queue \
                     regate /REPO [TARGET]` does"
                        .to_string(),
                ),
                (QueueScope::Repo(p), None) => self.regate_target(
                    Some(p),
                    target.as_deref(),
                    &format!("operator:{session_id}"),
                ),
                (_, repository) => self.regate_target(
                    repository.as_deref(),
                    target.as_deref(),
                    &format!("operator:{session_id}"),
                ),
            },
        };
        match said {
            Ok(line) => SlashReply {
                lines: vec![line],
                ok: true,
            },
            Err(why) => SlashReply {
                lines: vec![why],
                ok: false,
            },
        }
    }

    /// Answer every immediate slash verb queued while this turn runs, apply a queued mode and
    /// model line, and read a switch card that has been answered. True when the model moved,
    /// which is the retry's signal to ask the round again on the new door.
    pub(crate) fn service_head_commands(&mut self) -> bool {
        let before = self.model_name();
        self.sync_immediate_modes();
        self.apply_queued_mode();
        self.apply_queued_model_in(true);
        self.answer_queued_slashes(Self::handles_slash_while_busy);
        announce_deferred_slashes(&self.hub);
        if self.switch_ask.has_answer() {
            let _ = self.read_the_asked_switch(super::switch_ask::ReadAs::Boundary);
        }
        self.model_name() != before
    }

    /// Answer the queued slash lines `take` accepts, in order.
    pub(crate) fn answer_queued_slashes(&mut self, take: impl Fn(&str) -> bool) {
        while let Some(cmd) = self.hub.try_command_for_running_turn(|kind| match kind {
            CommandKind::Slash { line } => take(line),
            _ => false,
        }) {
            let CommandKind::Slash { line } = &cmd.kind else {
                unreachable!("the picker matched a slash line");
            };
            let line = line.clone();
            let parsed = Slash::parse(&line);
            let by = crate::nag_pause::NagBy::from_identity(&cmd.identity, &self.cfg.session_id);
            if let Some(reply) = self.busy_slash_reply(parsed, &line, by) {
                let (code, detail) = reply.warning(&line);
                self.hub.warn(code, detail);
            }
        }
    }
}

/// A queued slash verb the running turn will not answer now says so at once, rather than
/// standing in the queue in silence until the turn ends.
pub(crate) fn announce_deferred_slashes(hub: &Hub) {
    let deferred: Vec<QueuedCommand> = hub.queued_commands_matching(|kind| match kind {
        CommandKind::Slash { line } if Slash::parse(line).onto_engine() => true,
        CommandKind::Slash { line } => matches!(
            Slash::parse(line),
            Slash::Retry
                | Slash::Unknown { .. }
                | Slash::FlowyStatus
                | Slash::FlowyLogin { .. }
                | Slash::FlowyLogout
                | Slash::Gate(_)
                | Slash::Permissions { .. }
                | Slash::Shadow { .. }
                | Slash::Clear { .. }
                | Slash::Prune
                | Slash::Fork(_)
        ),
        _ => false,
    });
    for cmd in deferred {
        if !hub.mark_queued_said(&cmd.client_request_id) {
            continue;
        }
        if let CommandKind::Slash { line } = &cmd.kind {
            hub.warn(
                "slash",
                format!(
                    "/{}\nqueued behind the running turn; it runs when this turn ends",
                    crate::slash::echo(line)
                ),
            );
        }
    }
}

/// The read-only answers a turn's snapshot can give: refreshed by the harness whenever a fact
/// they read moves, and read by the immediate handler while the turn is blocked elsewhere.
#[derive(Debug, Clone)]
pub(crate) struct HeadAnswers {
    tools: SlashReply,
    boundary: SlashReply,
    models: SlashReply,
    jobs: Vec<String>,
}

impl Default for HeadAnswers {
    fn default() -> Self {
        HeadAnswers {
            tools: SlashReply {
                lines: vec!["session is not open yet".into()],
                ok: false,
            },
            boundary: SlashReply {
                lines: vec!["session is not open yet".into()],
                ok: false,
            },
            models: SlashReply {
                lines: vec!["session is not open yet".into()],
                ok: false,
            },
            jobs: vec!["session is not open yet".into()],
        }
    }
}

impl Harness {
    /// Recompute the read-only answers an immediate head command can quote.
    pub(crate) fn refresh_head_answers(&self) {
        let answers = HeadAnswers {
            tools: SlashReply {
                lines: self.tools_lines(),
                ok: true,
            },
            boundary: SlashReply {
                lines: self.boundary_lines(),
                ok: true,
            },
            models: self.models_listing_reply(),
            jobs: self.job_lines(),
        };
        *self.head_answers.write().unwrap_or_else(|e| e.into_inner()) = answers;
    }

    /// Install the handler that answers read-only verbs and asks the mid-turn WHEN card while
    /// this turn holds the session reader.
    pub(crate) fn install_head_sink(&self) {
        self.refresh_head_answers();
        self.hub.set_head_command_sink(Arc::new(ImmediateHead {
            hub: Arc::downgrade(&self.hub),
            switch_ask: self.switch_ask.clone(),
            answers: self.head_answers.clone(),
            session_id: self.cfg.session_id.clone(),
            providers_file: self.cfg.providers_file.clone(),
            stalled: self.stalled.clone(),
            supplies: self.supplies.clone(),
            parent: self.parent_point.is_some(),
            on_this_box: !self.cfg.in_a_guest(),
            bounded: self.commands_are_bounded(),
            workspace: self.cfg.workspace.clone(),
            perimeter: self.cfg.perimeter.clone(),
            backend: self.runtime.backend.clone(),
            mode_store: self.mode_store.clone(),
            gate: std::sync::Arc::downgrade(&self.runtime.gate),
            point_cell: self.point_cell.clone(),
            pending_modes: self.immediate_modes.clone(),
        }));
    }

    /// Fold a point `/mode` moved at the hub's immediate door into this harness: cfg, source,
    /// settings and the head snapshot. The gate and the store row moved when the line landed.
    pub(crate) fn sync_immediate_modes(&mut self) {
        let last = {
            let mut g = self
                .immediate_modes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            g.pop()
        };
        let Some(mode) = last else { return };
        self.cfg.mode = mode;
        *self.point_cell.lock().unwrap_or_else(|e| e.into_inner()) = mode;
        self.mode_source = "/mode, this session".into();
        self.point_is_own = true;
        let adjudicator = self.gate().describe();
        self.wiring.adjudicator = adjudicator;
        self.publish_settings();
        self.refresh_head_answers();
    }
}

/// The hub's immediate handler for a head command that arrives while a turn is running.
pub(crate) struct ImmediateHead {
    hub: Weak<Hub>,
    switch_ask: Arc<SwitchAsk>,
    answers: Arc<RwLock<HeadAnswers>>,
    session_id: String,
    providers_file: Option<std::path::PathBuf>,
    /// The stalled round takes a plain switch up as `now` at its own poll.
    stalled: Arc<std::sync::atomic::AtomicBool>,
    supplies: Option<(Vec<Prereq>, Seats)>,
    parent: bool,
    on_this_box: bool,
    bounded: bool,
    workspace: std::path::PathBuf,
    perimeter: Option<Arc<letibot_tools::exec::perimeter::Perimeter>>,
    backend: Arc<dyn letibot_tools::ExecBackend>,
    mode_store: Arc<RwLock<crate::modes::ModeStore>>,
    /// Weak: the gate holds this same hub (its adjudicator, its asker, its denial sink), so a
    /// strong handle here is a cycle that outlives the harness and keeps its store connection open.
    gate: Weak<std::sync::Mutex<Box<dyn letibot_tools::Gate>>>,
    point_cell: Arc<std::sync::Mutex<Mode>>,
    pending_modes: Arc<std::sync::Mutex<Vec<Mode>>>,
}

impl ImmediateHead {
    /// `Harness::reseat_network` for the immediate mode door.
    fn reseat_network(&self, mode: Mode) -> Result<Option<String>, String> {
        use letibot_tools::exec::{boundary, seat};
        if self.backend.boundary().is_none() {
            return Ok(None);
        }
        let Some(p) = self.perimeter.clone() else {
            return Ok(None);
        };
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        let r = crate::perimeter::resolved(&self.workspace, &home)?;
        let view = p.render(
            &mode,
            "this machine",
            &seat::present_under(&home),
            &home,
            &letibot_tools::exec::seat::SecretEnv::default(),
        )?;
        self.backend
            .reseat_egress(boundary::egress_for(view.egress, &r))
            .map_err(|e| {
                format!(
                    "the command boundary was not measured again ({e}), so the point this session \
                     opens at is the one it keeps"
                )
            })
    }

    /// A seat's ask for the `allow-all` in force is answered now: behind the turn it would run out
    /// the seat's patience. Any other ask waits for the reader, and so does a child's, whose
    /// parent may have narrowed since.
    fn offer_mode_ask(&self, hub: &Hub, cmd: &QueuedCommand, name: &str) -> bool {
        let at = *self.point_cell.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(asked) = Mode::parse(name) else {
            return false;
        };
        if self.parent || asked.name != Mode::ALLOW_ALL.name || at.name != Mode::ALLOW_ALL_HERE.name
        {
            return false;
        }
        hub.take_command_by_id(&cmd.client_request_id).is_some()
            && super::settle_if_in_force(hub, asked, at, &cmd.head_id, &cmd.client_request_id)
    }

    fn offer_mode(&self, hub: &Hub, cmd: &QueuedCommand, name: &str, consented: bool) -> bool {
        if self.parent {
            return false;
        }
        let current = || *self.point_cell.lock().unwrap_or_else(|e| e.into_inner());
        let mut mode = match Mode::parse(name) {
            Ok(m) => m,
            Err(e) => {
                hub.take_command_by_id(&cmd.client_request_id);
                hub.warn("mode_unknown", e);
                return true;
            }
        };
        let mut vouched = false;
        if let Some((have, seats)) = &self.supplies {
            if consented && mode.name == Mode::ALLOW_ALL.name && self.on_this_box {
                mode = Mode::ALLOW_ALL_HERE;
                vouched = true;
            }
            if let Err(why) = mode.check(have, *seats) {
                hub.take_command_by_id(&cmd.client_request_id);
                hub.warn(
                    "mode_set_refused",
                    format!("this session stays at `{}`: {why}", current().name),
                );
                return true;
            }
        } else if consented && mode.name == Mode::ALLOW_ALL.name {
            hub.take_command_by_id(&cmd.client_request_id);
            hub.warn(
                "mode_set_refused",
                format!(
                    "this session stays at `{}`: this session did not record what it can supply, so \
                     an unconfined `allow-all` cannot be confirmed against it",
                    current().name
                ),
            );
            return true;
        }
        if mode.decider == Decider::Model {
            return false;
        }
        // A pending adjudication holds the gate's lock: the point cannot move under it, so say
        // so at once and let the turn apply the queued line when the decision settles.
        let Some(gate) = self.gate.upgrade() else {
            // The harness that installed this door is gone, and its gate with it: no point left
            // to move, and the command stays queued for whoever holds the session.
            return false;
        };
        let mut gate = match gate.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::WouldBlock) => {
                if hub.mark_queued_said(&cmd.client_request_id) {
                    hub.warn(
                        "slash",
                        format!(
                            "/mode {name} — queued behind the running turn: a pending decision \
                             holds the gate, and it applies when that decision settles"
                        ),
                    );
                }
                return false;
            }
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        };
        if hub.take_command_by_id(&cmd.client_request_id).is_none() {
            return false;
        }
        let old = current();
        let reseated = match self.reseat_network(mode) {
            Ok(r) => r,
            Err(why) => {
                drop(gate);
                hub.warn(
                    "mode_set_refused",
                    format!("this session stays at `{}`: {why}", old.name),
                );
                return true;
            }
        };
        let dropped = match gate.set_mode(mode) {
            Ok(d) => d,
            Err(why) => {
                drop(gate);
                hub.warn(
                    "mode_set_refused",
                    format!("this session stays at `{}`: {why}", old.name),
                );
                return true;
            }
        };
        drop(gate);
        *self.point_cell.lock().unwrap_or_else(|e| e.into_inner()) = mode;
        let when =
            (consented && mode.name == Mode::ALLOW_ALL.name).then(letibot_flowy::seat::rfc3339_now);
        // As `Harness::move_mode_for`: a program's frame moves this session and not the project.
        let program = super::a_programs_head(hub, &cmd.head_id);
        if let Err(e) = crate::modes::record_at(
            &self.mode_store,
            (!program).then_some(self.workspace.as_path()),
            &self.session_id,
            mode,
            when.as_deref(),
        ) {
            hub.warn(
                "mode_unpersisted",
                format!(
                    "`{}` applies to this session now, but could not be recorded, so a restart \
                     will not bring it back: {e}",
                    mode.name
                ),
            );
        }
        self.pending_modes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(mode);
        let mut said = format!("this session is at `{}` from the next call", mode.name);
        if vouched {
            said.push_str(&format!(
                " — {}, and this point stands on your confirmation",
                super::consent_stands(self.bounded)
            ));
        }
        if dropped > 0 {
            said.push_str(&format!(
                " — {dropped} standing grant(s) taken under `{}` no longer apply",
                old.name
            ));
        }
        if let Some(what) = reseated {
            said.push_str(&format!(
                "; the command boundary was measured again, because what a point seats is what a \
                 command gets: {what}"
            ));
        }
        if program {
            said.push_str(Harness::SESSION_ONLY_NOTE);
        } else {
            said.push_str(&format!(
                ". {} is at `{}` from every later session too",
                self.workspace.display(),
                mode.name
            ));
        }
        hub.warn("mode_set", format!("{said}. {}", mode.summary));
        true
    }
}

impl HeadCommandSink for ImmediateHead {
    fn offer(&self, cmd: &QueuedCommand) -> bool {
        let Some(hub) = self.hub.upgrade() else {
            return false;
        };
        if !hub.turn_in_flight() {
            return false;
        }
        if let CommandKind::Mode { name, consented } = &cmd.kind {
            return self.offer_mode(&hub, cmd, name, *consented);
        }
        if let CommandKind::ModeConfirm { name, .. } = &cmd.kind {
            return self.offer_mode_ask(&hub, cmd, name);
        }
        let CommandKind::Slash { line } = &cmd.kind else {
            return false;
        };
        let parsed = Slash::parse(line);
        let snapshot = || {
            self.answers
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        };
        let read_only = match &parsed {
            Slash::Help(h) => Some(SlashReply {
                lines: vec![h.clone()],
                ok: false,
            }),
            Slash::Tools => Some(snapshot().tools),
            Slash::Boundary => Some(snapshot().boundary),
            Slash::Models => Some(snapshot().models),
            Slash::Job { job: None, .. } => Some(SlashReply {
                lines: snapshot().jobs,
                ok: true,
            }),
            _ => None,
        };
        if let Some(reply) = read_only {
            if hub.take_command_by_id(&cmd.client_request_id).is_none() {
                return false;
            }
            let (code, detail) = reply.warning(line);
            hub.warn(code, detail);
            return true;
        }
        // A person's bare `/models NAME` asks WHEN and applies nothing until answered; the
        // picker's `when` is the same question before an answer streams - the first-byte wait has
        // no round boundary to pose it at. A program's line keeps its named moment.
        let asks_now = match &parsed {
            s if s.onto_engine() => false,
            Slash::ModelsSet {
                when: ModelsWhen::Unasked,
                subagents: false,
                ..
            } => true,
            Slash::ModelsSet {
                when: ModelsWhen::Ask,
                subagents: false,
                ..
            } => !hub.round_is_streaming(),
            _ => false,
        };
        if asks_now
            && NagBy::from_identity(&cmd.identity, &self.session_id) == NagBy::Operator
            && !self.stalled.load(std::sync::atomic::Ordering::SeqCst)
        {
            if hub.take_command_by_id(&cmd.client_request_id).is_none() {
                return false;
            }
            match crate::harness::switch_ask::resolve_line(line, self.providers_file.as_deref()) {
                Err(why) => {
                    hub.warn(
                        "slash_refused",
                        format!("/{}\n{why}", crate::slash::echo(line)),
                    );
                }
                Ok((_, target, false)) => {
                    let now = self.switch_ask.now_name();
                    // The seats read where the line is answered: an explicit switch stands over a
                    // full door, and the answer says the round waits for a seat there.
                    let full = super::seats::move_refused_by_name(
                        &target,
                        &now,
                        self.providers_file.as_deref(),
                        &hub,
                    );
                    let said = super::models::pending_said_with(
                        &now,
                        &target,
                        super::models::SwitchWhen::TurnEnd,
                        full,
                    );
                    hub.warn("model_switch_pending", said.clone());
                    hub.warn("slash", format!("/{}\n{said}", crate::slash::echo(line)));
                    if let Err(why) = self.switch_ask.ask_when(&hub, line.clone(), false) {
                        hub.warn("model_switch_not_asked", why);
                    }
                }
                Ok(_) => {}
            }
            return true;
        }
        announce_deferred_slashes(&hub);
        false
    }
}
