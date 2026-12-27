//! A turn under the claude engine: the turn's words go to the session's `claude -p` on stdin, and
//! what streams back becomes this session's rows, events and cards. Claude Code runs the tools;
//! the rows, the cards and Stop stay letibot's.

pub(crate) mod carry;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::event::{Decider, DecisionOutcome, SubagentAsk};
use letibot_sessionlog::hub::{AnswerSink, Hub, Reply as HubReply};
use letibot_tokencore::store::slug_of;
use letibot_turn::{EventSink, FinishReason, SteeringSource, TurnEvent, TurnMetrics};

use super::*;
use crate::claude_engine::agents::AgentRow;
use crate::claude_engine::tasks::{News, Tasks};
use crate::claude_engine::{
    Ask, AskKind, Engine, Finish, Launch, Out, Proc, Spend, claude_id, has_transcript, user_message,
};
use crate::harness::turns::CapturingSink;

/// One process per session, kept between turns: background agents and their completion turns
/// outlive the turn that started them. A turn takes its process out and puts it back.
fn procs() -> &'static Mutex<HashMap<String, Proc>> {
    static P: OnceLock<Mutex<HashMap<String, Proc>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One task table per session, kept as long as its process is: a harness opened again over a live
/// process finds the rows it left.
fn tables() -> &'static Mutex<HashMap<String, Arc<Tasks>>> {
    static T: OnceLock<Mutex<HashMap<String, Arc<Tasks>>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The session's table, its moves written to the store and said to the heads from here on.
pub(crate) fn task_table(
    cfg: &Config,
    hub: &Arc<Hub>,
    registry: &Arc<letibot_sessionlog::registry::Registry>,
) -> Arc<Tasks> {
    let session = cfg.session_id.clone();
    let tasks = tables()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(session.clone())
        .or_default()
        .clone();
    let (at, hub) = (cfg.store_at(), Arc::downgrade(hub));
    let children = ChildSessions {
        session: session.clone(),
        workspace: cfg.workspace.display().to_string(),
        owner: cfg.owner.clone(),
        hub: hub.clone(),
        registry: Arc::downgrade(registry),
        at: cfg.store_at(),
        store: Mutex::new(None),
    };
    tasks.tell(Arc::new(move |news: &News| {
        let hub = hub.upgrade();
        let row = match news {
            News::Started(row) | News::Settled(row) => row,
            News::StopRefused(id, why) => {
                if let Some(h) = &hub {
                    h.warn(
                        "claude_task_stop_refused",
                        format!("Claude Code did not stop `{id}`: {why}"),
                    );
                }
                return;
            }
            News::Agent(agent) => return children.moved(agent),
            News::AgentItem(agent, item) => return children.said(agent, item),
        };
        if let Some(store) = at.as_ref().and_then(|at| at.open_existing().ok()) {
            let _ = store.put_job(&session, &row.record());
            // Claude Code tells its own model: nothing is owed at a restart.
            if !row.running() {
                let _ = store.deliver_job(&session, &row.id);
            }
        }
        if let Some(h) = hub.filter(|_| !row.running()) {
            h.publish(SessionEvent::JobSettled {
                job: row.id.clone(),
                state: row.state.clone(),
                produced: row.produced(),
                elapsed_ms: row.elapsed_ms(),
                edits: Vec::new(),
            });
        }
    }));
    tasks
}

/// Close a session's process: the engine was switched away, or the session closed.
pub(crate) fn release(session: &str) {
    let gone = procs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session);
    drop(gone);
    spends()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session);
}

/// Per-session Claude spend: the baseline `total_cost_usd` starts from, and the last total seen.
fn spends() -> &'static Mutex<HashMap<String, Spend>> {
    static S: OnceLock<Mutex<HashMap<String, Spend>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The sessions whose switch onto Claude Code has not been paid for yet. The session's own row is
/// the durable copy of this fact; this is the same fact for a session with no store, where there is
/// no restart to lose it and none to resend it after either.
fn carry_owed() -> &'static Mutex<HashSet<String>> {
    static C: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Seed a session's spend state: a resumed or forked transcript starts from history, not zero.
pub(crate) fn seed_spend(session: &str, carries_history: bool) {
    spends()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(session.to_string())
        .or_insert_with(|| Spend::new(carries_history));
}

/// One result's cumulative cost: what this daemon spent on it and the lifetime total.
fn observe_spend(session: &str, total_usd: f64) -> (u64, u64) {
    spends()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(session.to_string())
        .or_insert_with(|| Spend::new(false))
        .observe(total_usd)
}

const POLL: Duration = Duration::from_millis(100);
/// How long a wake waits for Claude Code to begin a turn of its own before it says there was none.
const WAKE_PATIENCE: Duration = Duration::from_secs(3);
const STOP_CARD: &str = "cc-stop";
/// What `/retry` says to Claude Code after its turn cap.
pub(crate) const GO_ON: &str =
    "You stopped at the turn cap, not at the end of the work. Continue from where you stopped.";

/// Where a person's answer on one of this engine's cards goes: back to the turn that raised it.
struct CardSink {
    tx: Mutex<Sender<(String, HubReply)>>,
    hub: Weak<Hub>,
}

impl AnswerSink for CardSink {
    fn answer(&self, req_id: &str, identity: &str, reply: &HubReply) -> bool {
        let sent = self
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send((req_id.to_string(), reply.clone()))
            .is_ok();
        if sent && let Some(hub) = self.hub.upgrade() {
            let option_id = match reply {
                HubReply::Permission { option_id, .. } => option_id.clone(),
                HubReply::Question(_) => "answered".into(),
            };
            hub.publish(SessionEvent::DecisionAnswered {
                req_id: req_id.to_string(),
                outcome: DecisionOutcome::Selected { option_id },
                by: Decider {
                    kind: "human".into(),
                    identity: identity.to_string(),
                },
                basis: "answered on the card; sent to Claude Code".into(),
                late: false,
            });
        }
        sent
    }

    fn cancel(&self, _why: &str) {}

    fn describe(&self) -> String {
        "the operator, for Claude Code's asks".into()
    }
}

/// An open card this turn raised.
enum Open {
    Ask(Box<Ask>, Instant),
    Stop,
}

/// What a turn keeps while it draws Claude Code's lines.
struct Drawn {
    appended: Vec<TranscriptItem>,
    answer: String,
    calls: usize,
    /// Calls drawn as running: Claude Code runs them, and a head counts a call busy until it ends.
    running: HashSet<String>,
}

impl Harness {
    /// `/models claude[/model][#id]`: this session's turns move to Claude Code. `max_turns=` on the
    /// line is this session's cap from here on, over the file's.
    pub(crate) fn run_on_claude(
        &mut self,
        mut choice: crate::claude_engine::Choice,
        max_turns: Option<crate::slash::TurnCap>,
        mut lines: Vec<String>,
    ) -> crate::slash::SlashReply {
        if let Some(why) = crate::claude_engine::seat_refusal(self.claude_seat()) {
            lines.push(format!("{why}; this session stays where it is"));
            return crate::slash::SlashReply { lines, ok: false };
        }
        release(&self.cfg.session_id);
        // Another model for the same conversation: the word names no session, so the one being
        // resumed is kept.
        if self.cfg.engine == Engine::Claude && choice.session.is_none() {
            choice.session = self.cfg.claude.session.clone();
        }
        self.cfg.engine = Engine::Claude;
        self.cfg.claude = choice;
        if let Some(cap) = max_turns {
            self.cfg.claude_max_turns = cap.turns();
            if let Some(store) = &self.store
                && let Err(why) =
                    store.set_claude_max_turns(&self.cfg.session_id, Some(cap.turns().unwrap_or(0)))
            {
                lines.push(format!("the turn cap holds until a restart: {why}"));
            }
        }
        self.claude_window = None;
        if let Some(store) = &self.store {
            let _ = store.set_window(&self.cfg.session_id, None);
        }
        // Claude Code judges its own calls: a shadow would watch a loop it cannot see.
        self.shadow = crate::shadow::Slot::Off;
        if let Err(why) = self.persist_provider_choice() {
            lines.push(why);
        }
        // Claude Code opens with no memory of this conversation. Say here what the first turn will
        // do about it, and mark it owed so that turn says it once.
        if let Some(said) = self.claude_carry_mark() {
            lines.push(said.into());
        }
        self.publish_settings();
        let cap = match self.cfg.claude_max_turns {
            Some(n) => format!(", --max-turns {n}"),
            None => String::new(),
        };
        lines.push(format!(
            "turns now run on Claude Code (`claude -p`, permission mode {}{cap}): it runs its \
             own tools; letibot keeps the rows, the cards and Stop",
            self.cfg.claude_permission_mode()
        ));
        crate::slash::SlashReply { lines, ok: true }
    }

    /// This session as the engine's refusal reads it.
    pub(crate) fn claude_seat(&self) -> crate::claude_engine::Seat<'_> {
        crate::claude_engine::Seat {
            depth: self.cfg.depth,
            narrowed: !self.cfg.downgrade.deny.is_empty(),
            here: matches!(
                self.cfg.placement,
                letibot_tools::builtins::task::Placement::Host
            ) && self.cfg.vm_attach.is_none(),
            point: self.cfg.mode.name,
        }
    }

    /// A turn opened by somebody's words.
    pub(crate) fn claude_rounds(&mut self) -> Result<Reply, HarnessError> {
        let (context, words) = trailing_rows(self.items());
        if words.trim().is_empty() && context.is_empty() {
            return Err(HarnessError::Setup(
                "a Claude Code turn needs words to send".into(),
            ));
        }
        // The first turn after a switch says the conversation the engine never saw, ahead of the
        // words and in the same message, so Claude Code reads one turn that has a past it was told.
        let carry = self.claude_carry_block();
        let mut sent: Vec<String> = Vec::with_capacity(context.len() + 1);
        if let Some(block) = &carry {
            sent.push(block.clone());
        }
        sent.extend(context);
        let line = user_message(&sent, &words);
        let out = self.claude_drive(Some(line))?;
        // Paid for once the bytes went. A turn that failed before writing owes it still, and the
        // next turn carries it.
        if carry.is_some() {
            self.claude_carry_paid();
        }
        out.ok_or_else(|| HarnessError::Setup("Claude Code opened no turn".into()))
    }

    /// Mark this session's switch owed, and say what the first turn will do about it. `None` when
    /// there is nothing to tell: no conversation yet, so nothing a turn could carry.
    fn claude_carry_mark(&self) -> Option<&'static str> {
        if self.claude_remembers_itself() {
            return Some(
                "this session's Claude Code transcript is resumed, so it already holds the \
                 conversation",
            );
        }
        // The session prompt is seated with, not said: a conversation is what came after it.
        if !self
            .items()
            .iter()
            .any(|i| !matches!(i, TranscriptItem::System { .. }))
        {
            return None;
        }
        carry_owed()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.cfg.session_id.clone());
        if let Some(store) = &self.store
            && let Err(why) = store.set_claude_carry_at(
                &self.cfg.session_id,
                Some(letibot_sessionlog::event::now_ms() as i64),
            )
        {
            self.hub.warn(
                "claude_carry_unrecorded",
                format!(
                    "the switch onto Claude Code could not write that this session's conversation \
                     is still owed to it ({why}). The next turn of this run carries it; a restart \
                     before that turn loses the carry and Claude Code starts without the \
                     conversation."
                ),
            );
        }
        Some("the conversation so far goes with the first turn on the engine")
    }

    /// The conversation to carry, or `None` when nothing is owed, when the engine starts holding its
    /// own memory of this session, or when the rows before this turn hold no words. The mark is
    /// cleared on every answer but one: a turn with nothing to say owes nothing either.
    fn claude_carry_block(&mut self) -> Option<String> {
        if !self.claude_carry_owed() {
            return None;
        }
        if self.claude_remembers_itself() {
            // It remembers already: the block would be a second telling of one conversation.
            self.claude_carry_paid();
            return None;
        }
        // The trailing rows are this turn's own words: they go after the block, not inside it.
        let end = trailing_start(self.items());
        let facts = self.harness_facts();
        let block = carry::block(&self.items()[..end], &facts, carry::BUDGET_CHARS);
        if block.is_none() {
            self.claude_carry_paid();
        }
        block
    }

    /// Whether this session moved onto Claude Code with a conversation the engine has not heard.
    fn claude_carry_owed(&self) -> bool {
        let in_memory = carry_owed()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&self.cfg.session_id);
        let in_the_row = self
            .store
            .as_ref()
            .and_then(|s| s.claude_carry_at(&self.cfg.session_id).ok())
            .flatten()
            .is_some();
        in_memory || in_the_row
    }

    /// The conversation has been said, or there was nothing to say.
    fn claude_carry_paid(&self) {
        carry_owed()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.cfg.session_id);
        if let Some(store) = &self.store {
            let _ = store.set_claude_carry_at(&self.cfg.session_id, None);
        }
    }

    /// Whether Claude Code would start this session holding its own memory of it: a transcript under
    /// the id it launches with, or a fork that copies one over.
    fn claude_remembers_itself(&self) -> bool {
        let id = self
            .cfg
            .claude
            .session
            .clone()
            .unwrap_or_else(|| claude_id(&self.cfg.session_id));
        has_transcript(&id) || self.cfg.claude_args.iter().any(|a| a == "--fork-session")
    }

    /// The wake under this engine: Claude Code spoke while no turn was open (a background agent
    /// finished, a monitor fired, a wakeup came due), so its turn is drawn as one of ours.
    pub(crate) fn claude_wake(&mut self) -> Result<Option<Reply>, HarnessError> {
        self.claude_drive(None)
    }

    /// Whether Claude Code wrote something between turns: a wake without it is letibot's own (a
    /// room line for this session's seat, a settlement) and takes the ordinary wake.
    pub(crate) fn claude_has_unread(&self) -> bool {
        procs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.cfg.session_id)
            .is_some_and(Proc::has_unread)
    }

    fn claude_launch(&self) -> Result<Launch, HarnessError> {
        let id = self
            .cfg
            .claude
            .session
            .clone()
            .unwrap_or_else(|| claude_id(&self.cfg.session_id));
        let resume = has_transcript(&id);
        let forks = self.cfg.claude_args.iter().any(|a| a == "--fork-session");
        // Two writers fork the transcript into competing branches: never resume one held elsewhere.
        // A fork writes under a new id, so the session it copies may stay held.
        if resume && !forks && letibot_claude::live::sessions().contains(&id) {
            return Err(HarnessError::Setup(format!(
                "Claude Code session `{id}` is held by another process on this box (a terminal, or \
                 another daemon); end it there first, or start a fresh one"
            )));
        }
        Ok(Launch {
            claude_id: id.clone(),
            resume,
            mode: self.cfg.claude_permission_mode(),
            model: self.cfg.claude.model.clone(),
            deny: self.cfg.claude_deny.clone(),
            extra: self.cfg.claude_args.clone(),
            rm_guard: std::env::current_exe()
                .ok()
                .map(|exe| format!("{} {}", exe.display(), crate::claude_engine::RM_GUARD_FLAG)),
            session: self.cfg.session_id.clone(),
            room_name: self.cfg.claude_room_name.clone(),
            max_turns: self.cfg.claude_max_turns,
        })
    }

    /// Take the session's process out of the map, starting one when there is none to write to.
    fn claude_take(&mut self) -> Result<Proc, HarnessError> {
        let session = self.cfg.session_id.clone();
        let held = procs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session);
        if let Some(p) = held.filter(Proc::usable) {
            return Ok(p);
        }
        let launch = self.claude_launch()?;
        let carries_history = launch.resume || launch.extra.iter().any(|a| a == "--fork-session");
        seed_spend(&session, carries_history);
        let bell = self.session_registry.bell().clone();
        let ring_id = session.clone();
        let ring: crate::claude_engine::Ring = Arc::new(move || bell.ring_wake(&ring_id));
        let hub = Arc::downgrade(&self.hub);
        let say: crate::claude_engine::Say = Arc::new(move |s| {
            if let Some(h) = hub.upgrade() {
                h.warn("claude_reaped", s);
            }
        });
        let proc = Proc::spawn(
            &self.cfg.workspace,
            &launch,
            ring,
            say,
            self.claude_tasks.clone(),
        )
        .map_err(|e| {
            HarnessError::Setup(format!("could not start `claude -p` for this session: {e}"))
        })?;
        self.claude_take_room_name();
        Ok(proc)
    }

    /// Draw this session's seat by the room name the operator gave its Claude Code, so a message
    /// to that name is this session's. The bridge inside `claude -p` says it too once it connects;
    /// this covers the time before, and a process that is not running.
    pub(crate) fn claude_take_room_name(&self) {
        if self.cfg.engine != Engine::Claude {
            return;
        }
        let Some(room) = &self.room else {
            return;
        };
        let Some(name) = self
            .cfg
            .claude_room_name
            .clone()
            .or_else(|| self.claude_old_seat_name(room))
        else {
            return;
        };
        if let Err(why) = room.nick(letibot_room::chat::label_of_handle(&name)) {
            self.hub.warn("claude_room_name", why);
        }
    }

    /// Claude Code keeps this session's context: letibot's rows are for heads and are never sent,
    /// so nothing folds, rolls or warms them on letibot's own door.
    pub(crate) fn context_is_claudes(&self) -> bool {
        self.cfg.engine == Engine::Claude
    }

    /// The name the Claude Code session this one resumes had as its own seat (`<box>/cc-<id>`),
    /// so a dm to its old handle reaches the session that continues it.
    fn claude_old_seat_name(&self, room: &crate::room::link::SessionRoom) -> Option<String> {
        let id = self.cfg.claude.session.as_deref()?;
        let local = format!("{}{id}", letibot_room::id::BRIDGE);
        room.roster_handles()
            .into_iter()
            .find(|(_, seat)| seat.rsplit('/').next() == Some(local.as_str()))
            .map(|(name, _)| name)
            .filter(|name| {
                letibot_room::chat::valid_nick(letibot_room::chat::label_of_handle(name))
            })
    }

    /// One turn: write `line` when there is one, then draw Claude Code's turn until its `result`.
    fn claude_drive(&mut self, line: Option<String>) -> Result<Option<Reply>, HarnessError> {
        let mut proc = self.claude_take()?;
        let out = self.claude_drive_with(&mut proc, line);
        proc.set_in_turn(false);
        if proc.usable() {
            procs()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(self.cfg.session_id.clone(), proc);
        }
        out
    }

    fn claude_drive_with(
        &mut self,
        proc: &mut Proc,
        line: Option<String>,
    ) -> Result<Option<Reply>, HarnessError> {
        proc.set_in_turn(true);
        let woken = line.is_none();
        // The session's point may have moved since the process started (`/mode`).
        let mode = self.cfg.claude_permission_mode();
        proc.set_mode(&mode)
            .map_err(|e| HarnessError::Setup(format!("claude stopped reading its input: {e}")))?;
        if let Some(line) = &line {
            proc.write(line).map_err(|e| {
                HarnessError::Setup(format!("claude stopped reading its input: {e}"))
            })?;
        }
        let (tx, answers) = mpsc::channel::<(String, HubReply)>();
        let sink: Arc<dyn AnswerSink> = Arc::new(CardSink {
            tx: Mutex::new(tx),
            hub: Arc::downgrade(&self.hub),
        });
        let began = Instant::now();
        let turn_id = format!("t-{}", letibot_transcript::mint_call_id());
        let mut events = CapturingSink::new(self.hub.clone());
        let mut opened = !woken;
        if opened {
            self.claude_turn_started(&mut events, &turn_id);
        }
        let mut steering = self.steering();
        let mut drawn = Drawn {
            appended: Vec::new(),
            answer: String::new(),
            calls: 0,
            running: HashSet::new(),
        };
        let mut stopped = false;
        let mut open: HashMap<String, Open> = HashMap::new();
        let finish = loop {
            match proc.lines.recv_timeout(POLL) {
                Ok(raw) => {
                    proc.took_a_line();
                    let mut done = None;
                    for out in proc.mapper.line(&raw) {
                        if !opened
                            && matches!(out, Out::TurnOpened | Out::Row(_) | Out::Approval(_))
                        {
                            opened = true;
                            self.claude_turn_started(&mut events, &turn_id);
                        }
                        match out {
                            Out::TurnOpened | Out::Task { .. } => {}
                            Out::Model { window, .. } => self.claude_window_reported(window),
                            Out::Delta(target, text) => events.emit(TurnEvent::Delta {
                                turn_id: turn_id.clone(),
                                target,
                                text,
                            }),
                            Out::Row(item) => {
                                self.claude_row_events(&item, &turn_id, &mut events, &mut drawn);
                                self.session.append_items(
                                    &self.engine,
                                    std::slice::from_ref(&item),
                                    &mut events,
                                )?;
                                drawn.appended.push(item);
                            }
                            Out::Approval(ask) => {
                                let card = ask.card(
                                    letibot_sessionlog::event::now_ms(),
                                    self.claude_asker(&ask),
                                );
                                if self.hub.post_relayed(card, sink.clone()) {
                                    open.insert(
                                        ask.req_id(),
                                        Open::Ask(Box::new(ask), Instant::now()),
                                    );
                                } else {
                                    let _ = proc.write(&ask.timed_out_line());
                                }
                            }
                            Out::Finished(f) => done = Some(f),
                        }
                    }
                    if let Some(f) = done {
                        if opened {
                            break f;
                        }
                        // A `result` with no turn before it: Claude Code's own empty turn.
                        return Ok(None);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !opened && began.elapsed() >= WAKE_PATIENCE {
                        return Ok(None);
                    }
                    self.claude_answers(proc, &answers, &mut open, &mut stopped);
                    self.claude_expire(proc, &mut open);
                    // A task's stop is worth asking for while the turn runs.
                    self.answer_queued_slashes(|line| {
                        matches!(
                            crate::slash::Slash::parse(line),
                            crate::slash::Slash::JobKill(_) | crate::slash::Slash::Job { .. }
                        )
                    });
                    while let Some(m) = steering.try_next() {
                        if m.urgent && self.stopped.load(Ordering::SeqCst) {
                            self.claude_stop(proc, &mut open, &sink, &mut stopped);
                        } else if !m.text.trim().is_empty() {
                            // stdin streaming: words said mid-turn are Claude Code's next turn.
                            let _ = proc.write(&user_message(&[], &m.text));
                        }
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.claude_close_cards(&mut open, "Claude Code's process ended");
                    return Err(HarnessError::Setup(
                        "`claude -p` exited in the middle of the turn".into(),
                    ));
                }
            }
        };
        self.claude_close_cards(&mut open, "the turn ended before an answer");
        // A call with no result by the turn's end is not left drawn as running.
        for call_id in drawn.running.drain() {
            self.hub.publish(tool_finished(
                &turn_id,
                &call_id,
                letibot_transcript::ToolOutcome::Failed {
                    reason: "no result before the turn ended".into(),
                },
                0,
            ));
        }
        self.reconcile(&mut events, &drawn.appended);
        self.persist()?;
        self.claude_limit(&finish);
        self.claude_turn_cap(&finish);
        let metrics = self.claude_finish_metrics(&turn_id, &finish, stopped, began);
        events.emit(TurnEvent::TurnFinished {
            turn_id,
            finish_reason: metrics.finish_reason,
            proposed_calls: false,
            metrics: Box::new(metrics.clone()),
        });
        Ok(Some(Reply {
            text: if drawn.answer.is_empty() {
                finish.text
            } else {
                drawn.answer
            },
            metrics: vec![metrics],
            rounds: 1,
            tool_calls: drawn.calls,
            truncated: false,
        }))
    }

    /// The window Claude Code reports for its answering model: the header measures against it, not
    /// letibot's own window, and the store keeps it for the head API.
    pub(crate) fn claude_window_reported(&mut self, window: u64) {
        if window == 0 || self.claude_window == Some(window) {
            return;
        }
        self.claude_window = Some(window);
        if let Some(store) = &self.store {
            let _ = store.set_window(&self.cfg.session_id, Some(window));
        }
        self.publish_settings_quietly();
    }

    /// One result's metrics: Claude Code's lifetime total becomes this daemon's delta, and the
    /// lifetime total rides along for the details `/status` shows.
    pub(crate) fn claude_finish_metrics(
        &mut self,
        turn_id: &str,
        f: &Finish,
        stopped: bool,
        began: Instant,
    ) -> TurnMetrics {
        let (cost_micros, lifetime_micros) = match f.cost_usd {
            Some(total) => {
                let (delta, lifetime) = observe_spend(&self.cfg.session_id, total);
                (Some(delta), Some(lifetime))
            }
            None => (None, None),
        };
        metrics_of(turn_id, f, stopped, began, cost_micros, lifetime_micros)
    }

    /// Which subagent an ask is from, by the child session its rows are in; `None` for the main
    /// conversation's own.
    pub(crate) fn claude_asker(&self, ask: &Ask) -> Option<SubagentAsk> {
        let agent = self.claude_tasks.agent(&ask.agent)?;
        Some(SubagentAsk {
            handle: child_ids(&self.cfg.session_id, &agent.call).0,
            task: agent.description,
            root: self.cfg.session_id.clone(),
            role: String::new(),
        })
    }

    /// The task id of the subagent whose child session is `child`.
    pub(crate) fn claude_agent_of(&self, child: &str) -> Option<String> {
        self.claude_tasks
            .agents()
            .into_iter()
            .find(|a| child_ids(&self.cfg.session_id, &a.call).0 == child)
            .map(|a| a.task)
            .filter(|t| !t.is_empty())
    }

    fn claude_turn_started(&self, sink: &mut CapturingSink, turn_id: &str) {
        sink.emit(TurnEvent::TurnStarted {
            turn_id: turn_id.to_string(),
            model: self.cfg.claude.word(),
            ledger_head: String::new(),
            began_ms: Some(letibot_sessionlog::event::now_ms()),
        });
    }

    /// What a main row says beyond itself: calls proposed and finished.
    fn claude_row_events(
        &self,
        item: &TranscriptItem,
        turn_id: &str,
        sink: &mut CapturingSink,
        drawn: &mut Drawn,
    ) {
        match item {
            TranscriptItem::Assistant {
                text, tool_calls, ..
            } => {
                for c in tool_calls {
                    drawn.calls += 1;
                    sink.emit(TurnEvent::ToolCallProposed {
                        turn_id: turn_id.to_string(),
                        call_id: c.id.clone(),
                        name: c.name.clone(),
                        args_digest: String::new(),
                        arguments: c.arguments.clone(),
                    });
                    drawn.running.insert(c.id.clone());
                    self.hub.publish(SessionEvent::ToolStarted {
                        turn_id: turn_id.to_string(),
                        call_id: c.id.clone(),
                        name: c.name.clone(),
                        access: String::new(),
                        holds: None,
                    });
                }
                if !text.is_empty() {
                    drawn.answer = text.clone();
                }
            }
            TranscriptItem::ToolResult {
                call_id,
                payload,
                outcome,
                ..
            } if drawn.running.remove(call_id) => {
                self.hub.publish(tool_finished(
                    turn_id,
                    call_id,
                    outcome.clone(),
                    payload.len() as u64,
                ));
            }
            _ => {}
        }
    }

    /// Answers that arrived on this turn's cards, written back to Claude Code.
    fn claude_answers(
        &mut self,
        proc: &mut Proc,
        answers: &Receiver<(String, HubReply)>,
        open: &mut HashMap<String, Open>,
        stopped: &mut bool,
    ) {
        while let Ok((req_id, reply)) = answers.try_recv() {
            match open.remove(&req_id) {
                Some(Open::Ask(ask, _)) => {
                    let _ = proc.write(&ask.answer_line(&reply));
                }
                Some(Open::Stop) => {
                    if matches!(&reply, HubReply::Question(q) if q.option == Some(0)) {
                        *stopped = true;
                        let _ = proc.interrupt();
                    } else {
                        // Kept running: the turn is not a stopped one after all.
                        self.stopped.store(false, Ordering::SeqCst);
                    }
                }
                None => {}
            }
        }
    }

    /// A permission nobody answered in time is denied; a question and a plan wait.
    fn claude_expire(&mut self, proc: &mut Proc, open: &mut HashMap<String, Open>) {
        let late: Vec<String> = open
            .iter()
            .filter_map(|(id, o)| match o {
                Open::Ask(ask, at)
                    if ask.kind() == AskKind::Permission
                        && at.elapsed() >= crate::claude_engine::ASK_PATIENCE =>
                {
                    Some(id.clone())
                }
                _ => None,
            })
            .collect();
        for id in late {
            if let Some(Open::Ask(ask, _)) = open.remove(&id) {
                let _ = proc.write(&ask.timed_out_line());
                self.hub
                    .withdraw_relayed(&id, "denied: no answer from the operator in 10 minutes");
            }
        }
    }

    /// Stop. With background work open it asks first, because Claude Code's interrupt also stops
    /// the background agents.
    fn claude_stop(
        &mut self,
        proc: &mut Proc,
        open: &mut HashMap<String, Open>,
        sink: &Arc<dyn AnswerSink>,
        stopped: &mut bool,
    ) {
        if *stopped || open.contains_key(STOP_CARD) {
            return;
        }
        let background = proc.open_tasks();
        if background > 0 && self.hub.post_relayed(stop_card(background), sink.clone()) {
            open.insert(STOP_CARD.to_string(), Open::Stop);
            return;
        }
        *stopped = true;
        let _ = proc.interrupt();
    }

    /// Every card still open when the turn ends is taken down.
    fn claude_close_cards(&mut self, open: &mut HashMap<String, Open>, why: &str) {
        for (id, _) in open.drain() {
            self.hub.withdraw_relayed(&id, why);
        }
    }

    /// A turn Claude Code stopped on `--max-turns`: the work is not done, so the row says where it
    /// stopped and `/retry` is armed to go on.
    fn claude_turn_cap(&mut self, f: &Finish) {
        self.claude_cap_hit = crate::claude_engine::hit_the_cap(f);
        if !self.claude_cap_hit {
            return;
        }
        let cap = match self.cfg.claude_max_turns {
            Some(n) => format!(" ({n})"),
            None => String::new(),
        };
        self.hub.warn(
            "claude_turn_cap",
            format!("Claude Code stopped at its turn cap{cap}; /retry continues"),
        );
    }

    /// Whether the last turn ended on the cap and this session is still on Claude Code.
    pub(crate) fn claude_capped(&self) -> bool {
        self.claude_cap_hit && self.cfg.engine == Engine::Claude
    }

    /// `/retry` after the cap: one more prompt, with a cap of its own.
    pub(crate) fn claude_go_on(&mut self) -> Result<Reply, HarnessError> {
        let row = TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![letibot_transcript::UserPart::Text { text: GO_ON.into() }],
        };
        self.submit_items_then(vec![row], |_| {})
    }

    /// This session's own cap, from its row; a row with none leaves the file's.
    pub(crate) fn restore_claude_turn_cap(&mut self) {
        let own = self
            .store
            .as_ref()
            .and_then(|s| s.claude_max_turns(&self.cfg.session_id).ok())
            .flatten();
        if let Some(n) = own {
            self.cfg.claude_max_turns = (n > 0).then_some(n);
        }
    }

    /// A turn Claude Code ended on its usage limit is a notice with the reset, the same object a
    /// provider's limit is.
    fn claude_limit(&self, f: &Finish) {
        let Some(reset) = limit_of(f, letibot_sessionlog::event::now_ms()) else {
            return;
        };
        let now = letibot_sessionlog::event::now_ms();
        let first = f.text.lines().next().unwrap_or("").to_string();
        self.hub.publish(SessionEvent::ProviderTrouble {
            kind: "rate_limit".into(),
            model: self.cfg.claude.word(),
            detail: first.clone(),
            reset_ms: reset,
            count: 1,
            switched_to: None,
        });
        let when = match reset {
            Some(at) => format!(
                "it resets in {} minute(s)",
                at.saturating_sub(now) / 60_000 + 1
            ),
            None => "it did not say when it resets".into(),
        };
        self.hub.warn(
            "claude_limit",
            format!("Claude Code hit its usage limit ({first}); {when}"),
        );
    }
}

/// `Some(reset)` when a turn ended on Claude Code's usage limit, with the reset when its words
/// name one; `None` for any other ending.
fn limit_of(f: &Finish, now_ms: u64) -> Option<Option<u64>> {
    let lower = f.text.to_ascii_lowercase();
    let limited = lower.contains("limit reached")
        || (f.is_error && (lower.contains("usage limit") || lower.contains("rate limit")));
    limited.then(|| crate::mergequeue::model_limit::reset_in_run_words(&f.text, now_ms))
}

/// The child session and its transcript for a subagent `call` of `session`.
fn child_ids(session: &str, call: &str) -> (String, String) {
    let call: String = call.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let child = format!("{session}-agent-{call}");
    let transcript = format!("{child}#t0");
    (child, transcript)
}

/// A call Claude Code ran, settled for the heads that drew it running.
fn tool_finished(
    turn_id: &str,
    call_id: &str,
    outcome: letibot_transcript::ToolOutcome,
    bytes: u64,
) -> SessionEvent {
    SessionEvent::ToolFinished {
        turn_id: turn_id.to_string(),
        call_id: call_id.to_string(),
        outcome,
        payload_digest: String::new(),
        inline_bytes: bytes,
        full_bytes: bytes,
        spill: None,
        repairs: 0,
        edits: Vec::new(),
    }
}

/// The card Stop raises while background work is open.
fn stop_card(background: usize) -> SessionEvent {
    SessionEvent::DecisionRequested {
        req_id: STOP_CARD.into(),
        subagent: None,
        kind: "question".into(),
        call_id: None,
        access: String::new(),
        summary: format!(
            "Stop the turn and {background} background task(s)? Claude Code's stop ends both."
        ),
        target: String::new(),
        write_targets: Vec::new(),
        edits: Vec::new(),
        detail: String::new(),
        options: Vec::new(),
        options_note: String::new(),
        choices: vec![
            "Stop the turn and the background work".into(),
            "Keep it running".into(),
        ],
        because: String::new(),
        advice: None,
        shadow: None,
        deadline: None,
        on_timeout: letibot_sessionlog::event::OnTimeout::Ask,
    }
}

/// Claude Code's subagents as letibot children: a stored session each, `<session>-agent-<call>`
/// under this one, and the event a head draws it from. Run on the process's reader thread, so a
/// background agent moves between turns too.
struct ChildSessions {
    session: String,
    workspace: String,
    owner: String,
    hub: Weak<Hub>,
    registry: Weak<letibot_sessionlog::registry::Registry>,
    at: Option<crate::config::StoreAt>,
    /// Opened at the first subagent and kept: a busy one writes many rows a second.
    store: Mutex<Option<Store>>,
}

impl ChildSessions {
    /// A subagent started, moved or ended.
    fn moved(&self, agent: &AgentRow) {
        self.stored(agent, |_, _| Ok(()));
        let (child, _) = child_ids(&self.session, &agent.call);
        let slug = slug_of(&agent.description);
        if let Some(r) = self.registry.upgrade() {
            r.set_slug(&child, &slug);
            r.set_child_running(&child, agent.running());
        }
        if let Some(h) = self.hub.upgrade() {
            h.publish(SessionEvent::Subagent {
                subagent_id: child,
                state: agent.state.clone(),
                prompt: agent.said.chars().take(200).collect(),
                role: agent.role.clone(),
                task: agent.prompt.clone(),
                model: agent.model.clone(),
                answer: agent.answer.clone(),
                slug,
            });
        }
    }

    /// A row of a subagent's own conversation.
    fn said(&self, agent: &AgentRow, item: &TranscriptItem) {
        self.stored(agent, |store, transcript| {
            let seq = store.item_count(transcript).map_err(|e| e.to_string())?;
            // No ledger: letibot never renders a prompt from these rows, so each is empty and
            // starts where the borrowed prefix ends, which is what the store anchors rows to.
            let at = store
                .transcript_prefix_id(transcript)
                .map_err(|e| e.to_string())?
                .and_then(|p| store.stable_prefix_meta(&p).ok().flatten())
                .map_or(0, |m| m.n_tokens);
            let row = letibot_tokencore::LedgerRow {
                item_id: format!("{transcript}-{seq}"),
                tok_offset: at,
                tok_len: 0,
                h_k: [0; 32],
            };
            store
                .append_items(transcript, seq, [(item, &row, &[][..])])
                .map_err(|e| e.to_string())
        });
        self.moved(agent);
    }

    /// `write` against the child's transcript, its session row made and brought up to date first.
    /// Said and not retried: Claude Code's own `subagents/` file still holds every row.
    fn stored(&self, agent: &AgentRow, write: impl FnOnce(&Store, &str) -> Result<(), String>) {
        let Some(at) = &self.at else {
            return;
        };
        let (child, transcript) = child_ids(&self.session, &agent.call);
        let mut held = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let done = (|| {
            if held.is_none() {
                *held = Some(at.open_existing().map_err(|e| e.to_string())?);
            }
            let store = held.as_ref().ok_or("no store")?;
            self.child_row(store, agent, &child, &transcript)?;
            write(store, &transcript)
        })();
        drop(held);
        if let (Err(why), Some(h)) = (done, self.hub.upgrade()) {
            h.warn(
                "claude_child_unstored",
                format!("a Claude Code subagent's row was not stored as `{child}`: {why}"),
            );
        }
    }

    fn child_row(
        &self,
        store: &Store,
        agent: &AgentRow,
        child: &str,
        transcript: &str,
    ) -> Result<(), String> {
        let said = |e: letibot_tokencore::store::StoreError| e.to_string();
        if store.session(child).map_err(said)?.is_none() {
            let title = match agent.description.as_str() {
                "" => format!("Claude Code subagent ({})", agent.call),
                d => d.to_string(),
            };
            store
                .put_session(&letibot_tokencore::store::SessionRecord {
                    id: child.to_string(),
                    title: Some(title),
                    model_id: "claude".into(),
                    dialect_sha: String::new(),
                    workspace_root: self.workspace.clone(),
                    owner: self.owner.clone(),
                    approvers: Vec::new(),
                    role: Some("claude-code".into()),
                    parent_session_id: Some(self.session.clone()),
                })
                .map_err(said)?;
        }
        if store.current_transcript_id(child).map_err(said)?.is_none() {
            // The prefix row must exist: the parent's own, since the child has none of its own.
            let parent = store
                .current_transcript_id(&self.session)
                .map_err(said)?
                .ok_or("the parent has no transcript")?;
            let prefix = store
                .transcript_prefix_id(&parent)
                .map_err(said)?
                .ok_or("the parent transcript has no prefix row")?;
            store
                .put_transcript(transcript, child, &prefix)
                .map_err(said)?;
        }
        if !agent.model.is_empty() {
            store
                .set_provider_choice(child, Some(&agent.model))
                .map_err(said)?;
        }
        if agent.tokens > 0 {
            store
                .set_context(child, Some(agent.tokens), None, None)
                .map_err(said)?;
        }
        Ok(())
    }
}

/// The user rows after the last thing anyone else said: an agent row is context the daemon put
/// there, every other row is somebody's words.
fn trailing_rows(items: &[TranscriptItem]) -> (Vec<String>, String) {
    let start = trailing_start(items);
    let mut context = Vec::new();
    let mut words = Vec::new();
    for i in &items[start..] {
        if let TranscriptItem::User { parts, speaker } = i {
            let text = parts
                .iter()
                .filter_map(|p| match p {
                    letibot_transcript::UserPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if text.trim().is_empty() {
                continue;
            }
            match speaker {
                letibot_transcript::Speaker::Agent => context.push(text),
                _ => words.push(text),
            }
        }
    }
    (context, words.join("\n\n"))
}

/// Where the trailing rows begin. Everything before this index is the conversation a switch carries
/// and everything from it on is what this turn is saying; one function owns the line because the two
/// must not overlap, and a row sent twice in one message is a row the engine reads as said twice.
fn trailing_start(items: &[TranscriptItem]) -> usize {
    items
        .iter()
        .rposition(|i| !matches!(i, TranscriptItem::User { .. }))
        .map_or(0, |i| i + 1)
}

/// Claude Code's own counts and cost. No ledger and no prefix check: neither means anything for a
/// prompt this daemon never builds.
fn metrics_of(
    turn_id: &str,
    f: &Finish,
    stopped: bool,
    began: Instant,
    cost_micros: Option<u64>,
    lifetime_micros: Option<u64>,
) -> TurnMetrics {
    let wall_ms = began.elapsed().as_millis() as u64;
    let prompt = f.input_tokens + f.cache_read + f.cache_write;
    TurnMetrics {
        turn_id: turn_id.to_string(),
        model: "claude-code".into(),
        dialect_template_sha: String::new(),
        ledger_head_sent: String::new(),
        prompt_tokens: prompt,
        cached_tokens: f.cache_read,
        predicted_tokens: f.output_tokens,
        prompt_tokens_server: prompt,
        prompt_processed: f.input_tokens + f.cache_write,
        finish_reason: if stopped || f.is_error {
            FinishReason::Aborted
        } else {
            FinishReason::Eos
        },
        prompt_ms: 0.0,
        predicted_ms: f.duration_ms as f64,
        draft_n: 0,
        draft_n_accepted: 0,
        id_slot: -1,
        n_busy_slots: None,
        prefix_check: letibot_turn::prefix::PrefixCheck::FirstTurn,
        cost: letibot_backend::TurnCost {
            meter: letibot_backend::Meter::Metered,
            prompt_tokens: prompt,
            cached_tokens: f.cache_read,
            generated_tokens: f.output_tokens,
            wall_ms,
            micros_usd: cost_micros,
        },
        lifetime_cost_micros_usd: lifetime_micros,
        wall_ms,
        first_byte_ms: None,
    }
}

#[cfg(test)]
mod tests;
