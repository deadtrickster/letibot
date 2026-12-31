//! The half a head was missing: a way to answer a gate, and a way to answer a question.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_sessionlog::event::{
    Decider, DecisionOption, DecisionOutcome as WireOutcome, ModelAdvice as WireAdvice,
    OnTimeout as WireOnTimeout, OptionKind, SessionEvent, SubagentAsk,
};
use letibot_sessionlog::hub::{AnswerSink, Hub, Reply};
use letibot_sessionlog::pending_asks::RelayedCall;
use letibot_sessionlog::protocol::{REJECT_EXPIRED_DECISION, REJECT_UNKNOWN_DECISION};
use letibot_tools::adjudicate::{
    AdjudicationDecision, AdjudicationRequest, Adjudicator, DecisionOutcome, ModelAdvice,
    OnTimeout, OptionKind as ToolOptionKind, RequestKind,
};
use letibot_tools::authorise::ASK_AGAIN;
// The question vocabulary, which is not the adjudication vocabulary: a permission is
// answered by an option id and a question by a person's words, and neither may settle the
// other. `Hub::submit` refuses that crossing at the door, and these types are why it can.
use letibot_tools::builtins::intent::{AskError, Headless, Question, QuestionAnswer, Questioner};

/// How long a person gets to answer before the gate fails closed. Not forever, because a
/// wait inside a tool call holds the daemon's only worker: a session whose operator walked
/// away would stop every other session on the box.
pub const ANSWER_BUDGET: Duration = Duration::from_secs(300);

/// How often a card with no head at all looks again for one. Nothing tells a session's waiter that
/// another session of the daemon gained a head, so it looks, and a person's attach is seen within
/// this long rather than at the deadline.
const HEAD_WATCH: Duration = Duration::from_millis(250);

/// How many asks whose deadline passed are remembered, so an answer that is late is refused with
/// what happened instead of dropped. An answerer is late by seconds, not by sessions.
const EXPIRED_KEEP: usize = 64;

/// What became of one open request.
enum Slot {
    /// Posted, nobody has said anything.
    Waiting,
    /// A head answered. `by` is read from the connection the answer arrived on and
    /// never from the answer itself.
    Answered { reply: Reply, by: String },
    /// An interrupt or a close arrived while this was open.
    Cancelled { why: String },
    /// The deadline passed with nobody answering. Kept, bounded by [`EXPIRED_KEEP`], so a late
    /// answer is refused with what happened rather than dropped.
    Expired { at_ms: u64, told: String },
}

/// The rendezvous: one slot per open request, and the condvar the tool thread sleeps on.
/// Owned by the session and shared with the hub as its [`AnswerSink`]. It has no `&mut
/// self` method on purpose
pub struct Answers {
    slots: Mutex<HashMap<String, Slot>>,
    /// The [`Slot::Expired`] ids, oldest first: the bound is on them, and the oldest takes its
    /// slot with it.
    expired: Mutex<VecDeque<String>>,
    cv: Condvar,
    /// `(req_id, glob)` for the last answer that carried one, so
    /// [`HeadAdjudicator::last_pattern`] can pick it up after `ask` returns. Keyed by request
    /// so a pattern can only be applied to the call it was typed against.
    pattern: Mutex<Option<(String, String, bool)>>,
}

impl Default for Answers {
    fn default() -> Self {
        Answers::new()
    }
}

impl Answers {
    pub fn new() -> Answers {
        Answers {
            slots: Mutex::new(HashMap::new()),
            expired: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            pattern: Mutex::new(None),
        }
    }

    /// The glob that came with the answer to `req_id`, taken so it cannot be read twice. `None`
    /// for any other request: a pattern typed against one call must never reach the rule
    /// written for another.
    /// The glob typed with `req_id`'s answer, and whether that answer was bounded (see
    /// [`Reply::Permission`]).
    pub fn take_pattern(&self, req_id: &str) -> Option<(String, bool)> {
        let mut g = self.pattern.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some((id, p, bounded)) if id == req_id => {
                let p = (p.clone(), *bounded);
                *g = None;
                Some(p)
            }
            _ => None,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Open a slot and wait on it, up to `budget`. The slot is inserted before the caller
    /// publishes the question, so an answer that arrives while the publish is still fanning out
    /// has somewhere to land.
    fn wait(&self, req_id: &str, budget: Duration) -> Waited {
        match self.wait_until(req_id, Instant::now() + budget) {
            Some(w) => w,
            None => self.take(req_id),
        }
    }

    /// Wait until the slot is settled, or `until` passes. `None` is *still open*, which is what a
    /// caller watching for a head to arrive looks for; the slot is left in place for it.
    fn wait_until(&self, req_id: &str, until: Instant) -> Option<Waited> {
        let mut g = self.lock();
        // `or_insert`, never `insert`: `ask` creates the slot before it publishes, so a head
        // that answers inside that window has already set `Answered`, and an unconditional
        // insert here would put `Waiting` back over it and drop the answer.
        g.entry(req_id.to_string()).or_insert(Slot::Waiting);
        loop {
            match g.get(req_id) {
                Some(Slot::Answered { .. }) | Some(Slot::Cancelled { .. }) | None => break,
                // An expired slot is a record a late answer reads, not a waiter: nobody waits on
                // an id twice, so this arm only exists to be exhaustive.
                Some(Slot::Waiting) | Some(Slot::Expired { .. }) => {}
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let (next, _) = self
                .cv
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
        }
        match g.remove(req_id) {
            Some(Slot::Answered { reply, by }) => Some(Waited::Answered { reply, by }),
            Some(Slot::Cancelled { why }) => Some(Waited::Cancelled { why }),
            // `Waiting` at the deadline, or gone entirely. Both are *nobody answered*.
            _ => Some(Waited::TimedOut),
        }
    }

    /// Take the slot out and read it. A slot still `Waiting`, or gone entirely, is *nobody
    /// answered*; an answer that landed between the last look and this call is still read.
    fn take(&self, req_id: &str) -> Waited {
        let mut g = self.lock();
        // An expired slot is a record, not a waiter: left for the late answer it refuses.
        if matches!(g.get(req_id), Some(Slot::Expired { .. })) {
            return Waited::TimedOut;
        }
        match g.remove(req_id) {
            Some(Slot::Answered { reply, by }) => Waited::Answered { reply, by },
            Some(Slot::Cancelled { why }) => Waited::Cancelled { why },
            _ => Waited::TimedOut,
        }
    }

    /// Post a request to the heads and wait for one of them to settle it.
    pub fn ask(
        self: &Arc<Self>,
        hub: &Arc<Hub>,
        req: &AdjudicationRequest,
        budget: Duration,
        subagent: Option<&SubagentAsk>,
        gate: Option<&letibot_sessionlog::pending_asks::AskerGate>,
        unattended: crate::leticode_config::Unattended,
    ) -> AdjudicationDecision {
        let started = Instant::now();
        let mut cards = CardRoute::of(hub);
        let who = cards.who.clone();
        let route = cards.set.clone();
        // The main session's oracle may settle a relayed read before any card goes up. Its
        // allow is the asker's gate's to keep, like any answer; anything else is the card's line.
        let call = route
            .as_ref()
            .map(|_| relayed_call(req, hub, subagent, gate));
        let mut line = None;
        if let (Some(set), Some(call)) = (&route, &call)
            && let Some(oracle) = set.oracle()
            && crate::shadow::permission::relayed_read(call, &home()).is_ok()
        {
            let d = oracle.decide(req);
            if matches!(&d.outcome, DecisionOutcome::Selected { option_id } if option_id == "allow_once")
            {
                return d;
            }
            line = Some(format!("{} would ask - {}", d.by, one_line(&d.basis)));
        }

        // Nobody can answer, and the operator said what that means: a session with no head is not
        // one where a card is a question, it is one where the card waits out its whole budget and
        // then fails closed, every time. `Review` is that old behaviour and needs nothing here.
        // "Nobody" includes the escalation route: a queue session with no head of its own hands its
        // cards to the main session's, and a main session nobody is attached to is nobody too.
        // Neither arm publishes anything: the ask's own row is written by the gate, and that row is
        // what `/gate grant` reaches, so a card nobody can see would be a screen nobody is at.
        let can_answer = match &route {
            Some(set) => set.main().is_some_and(|m| !m.deciding_heads().is_empty()),
            None => !who.is_empty(),
        };
        if !can_answer && unattended != crate::leticode_config::Unattended::Review {
            let basis = match unattended {
                crate::leticode_config::Unattended::Queue => format!(
                    "no head is attached to this session, and `[automode] unattended = \"queue\"`: the \
                     ask is filed as the row `{}` and this call did not run. Nothing was asked, so \
                     nothing was refused; the operator answers it with `/gate grant {}` and the \
                     session is told when they do",
                    req.id, req.id
                ),
                _ => "no head is attached to this session, and `[automode] unattended = \"refuse\"`: \
                      the call did not run and no card was raised. Nothing was decided - change what \
                      you are doing, or take a path that needs no answer"
                    .to_string(),
            };
            return AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Unavailable,
                by: "gate:unattended".into(),
                basis,
                latency_ms: started.elapsed().as_millis() as u64,
                grant_at: None,
            };
        }

        let deadline_ms = unix_millis() + budget.as_millis() as u64;
        // A relayed queue session's card keeps its session rungs at the queue's scope.
        let queue_card = route.is_some()
            && letibot_tools::grant_ledger::queue_of(
                &subagent.map_or_else(|| hub.session_id(), |s| s.handle.clone()),
            )
            .is_some();
        // The slot exists before the question does. See `wait`.
        let waited = {
            let mut g = self.lock();
            g.insert(req.id.clone(), Slot::Waiting);
            drop(g);
            let mut card = pose(req, deadline_ms, subagent);
            if route.is_some() {
                card = without_durable(card);
            }
            if queue_card {
                card = queue_scoped(card);
            }
            hub.publish(card.clone());
            cards.post(&card, self.clone(), line, call);
            // The yellow card says why it is yellow: the call is still `Proposed`, so this
            // note is the only thing on it that explains the wait. A subagent's note lands on
            // the root's hub where its card did, and the root has no such call to hang it on.
            let note = if who.is_empty() {
                format!(
                    "no head is attached yet: the card waits for one for up to {}s, then nothing \
                     runs",
                    budget.as_secs()
                )
            } else {
                format!(
                    "waiting for you: the ask is open for {}s, then nothing runs",
                    budget.as_secs()
                )
            };
            hub.publish(SessionEvent::ToolProgress {
                turn_id: req.turn_id.clone(),
                call_id: req.call_id.clone(),
                note,
            });
            match &route {
                // An escalated card is for the main session's head alone.
                Some(_) => self.wait(&req.id, budget),
                None => self.wait_watching_peers(&req.id, budget, &card, &mut cards),
            }
        };

        let latency_ms = started.elapsed().as_millis() as u64;
        let decision = match waited {
            Waited::Answered { reply, by } if route.is_some() && durable_reply(req, &reply) => {
                AdjudicationDecision::unavailable(
                    req,
                    "gate:relayed",
                    &format!(
                        "{by} answered `allow_always` on a relayed card, which does not offer it: \
                         a rule from a queue session's ask would cover the whole box. Nothing ran."
                    ),
                )
            }
            Waited::Answered { reply, by } => {
                if let Reply::Permission {
                    pattern: Some(p),
                    bounded,
                    ..
                } = &reply
                {
                    *self.pattern.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((req.id.clone(), p.clone(), *bounded));
                }
                let mut d = settle(req, &reply, &by, latency_ms);
                // The card named the queue on its session rungs, so the answer does too.
                if queue_card {
                    d.grant_at = Some(letibot_tools::grant_ledger::GrantAt::Queue);
                }
                d
            }
            // Nobody decided, so `by` is the gate and not the heads that were asked - the
            // heads are named in the basis. A `human:` here would file timeouts in the corpus
            // as a person's refusals.
            Waited::TimedOut => {
                // Read again rather than assume: a head may have attached and stayed silent, and
                // the sentence that says who was asked must be the ones who were there at the end.
                let mut asked = hub.deciding_heads();
                for peer in &cards.relaid {
                    asked.extend(peer.deciding_heads());
                }
                asked.sort();
                asked.dedup();
                let basis = if asked.is_empty() {
                    // The card expired with nobody there. Said in the words the no-head refusal
                    // always used, because it is the same fact with a deadline on it.
                    one_line(&no_head(subagent, budget))
                } else {
                    // A sentence the model can act on: it is the refusal's `basis` on the call's
                    // row and what a late answerer reads back, so it says what to do.
                    format!(
                        "the approval timed out: nobody answered within {}s (asked {}). This is not a \
                         denial — nobody decided — so nothing ran and nothing changed; {ASK_AGAIN}.",
                        budget.as_secs(),
                        asked.join(",")
                    )
                };
                // Remembered before the close is published, so an answer that lands in between
                // is refused as late rather than dropped.
                self.expire(&req.id, deadline_ms, &basis);
                AdjudicationDecision {
                    request_id: req.id.clone(),
                    outcome: DecisionOutcome::Timeout,
                    by: "gate:timeout".into(),
                    basis,
                    latency_ms,
                    grant_at: None,
                }
            }
            Waited::Cancelled { why } => AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Cancelled,
                by: "gate:interrupt".into(),
                basis: format!("the decision was cancelled before anybody answered: {why}"),
                latency_ms,
                grant_at: None,
            },
        };
        // The open decision is closed on every path, including the ones nobody answered, and
        // on every head it was shown to.
        let closed = close(req, &decision);
        cards.close(&req.id, &closed, effect_of(&decision.outcome));
        hub.publish(closed);
        decision
    }

    /// Wait for an answer, and for a head: a card raised before any head was attached is not
    /// refused, it waits out its expiry. The asking session's own hub already carries it, so a
    /// head attaching THERE finds it in its snapshot; a session of this daemon that had nobody
    /// when the card was posed has to be looked at again, because nothing tells us it gained one.
    fn wait_watching_peers(
        self: &Arc<Self>,
        req_id: &str,
        budget: Duration,
        card: &SessionEvent,
        cards: &mut CardRoute,
    ) -> Waited {
        let until = Instant::now() + budget;
        loop {
            let slice = until.min(Instant::now() + HEAD_WATCH);
            match self.wait_until(req_id, slice) {
                Some(w) => return w,
                None if Instant::now() >= until => return self.take(req_id),
                None => {}
            }
            let sink: Arc<dyn AnswerSink> = self.clone();
            cards.look_again(card, &sink);
        }
    }
}

enum Waited {
    Answered { reply: Reply, by: String },
    TimedOut,
    Cancelled { why: String },
}

// ---------------------------------------------------------------------------
// `ask_user_question`: the other vocabulary, on the same rendezvous.
// ---------------------------------------------------------------------------

impl Answers {
    /// Post a question to the heads and wait for one of them to answer it. The rendezvous is
    /// [`Answers::ask`]'s, because the deadlock is the same one. What differs is the payload
    /// each way: the card is posed with `kind
    pub fn ask_question(
        self: &Arc<Self>,
        hub: &Arc<Hub>,
        q: &Question,
        budget: Duration,
    ) -> Result<(QuestionAnswer, String), AskError> {
        // Read, not assumed, and asked before anything is posted - the same check
        // `Answers::ask` makes, for the same reason.
        let (who, route) = match escalation(hub) {
            Some((set, main)) => (vec![main], Some(set)),
            None => (hub.deciding_heads(), None),
        };
        if who.is_empty() {
            return Err(AskError::NoHead(no_head_for_a_question()));
        }

        let req_id = question_id(&hub.session_id());
        let deadline_ms = unix_millis() + budget.as_millis() as u64;
        // The slot exists before the question does. See `Answers::wait`.
        let waited = {
            let mut g = self.lock();
            g.insert(req_id.clone(), Slot::Waiting);
            drop(g);
            let card = pose_question(&req_id, q, deadline_ms);
            hub.publish(card.clone());
            if let Some(set) = &route {
                set.post(relayed(card, hub, set), self.clone());
            }
            self.wait(&req_id, budget)
        };

        // The open card is closed on every path, including the ones nobody answered: an
        // unclosed `DecisionRequested` stays in the head's open set for the life of the
        // session, and the hub then accepts an answer to a question that is over.
        let close = |outcome: WireOutcome, by: Decider, basis: String| {
            let closed = close_question(&req_id, outcome, by, basis);
            if let Some(set) = &route {
                set.settle(&req_id, closed.clone());
            }
            hub.publish(closed);
        };

        match waited {
            Waited::Answered {
                reply: Reply::Question(wire),
                by,
            } => {
                let a = to_tool_answer(&wire);
                // The same renderer the model reads, flattened onto one line, so the head
                // and the tool cannot disagree about what the person said.
                let basis = one_line(&a.render(q));
                close(
                    WireOutcome::Cancelled,
                    Decider {
                        // A bridge seat's answer is an agent's, as a permission's is in `settle`.
                        kind: if letibot_sessionlog::is_agent_identity(&by) {
                            "agent".into()
                        } else {
                            "human".into()
                        },
                        identity: by.clone(),
                    },
                    basis,
                );
                Ok((a, by))
            }
            // The other vocabulary's reply. `Hub::submit` refuses it at the door, so it is
            // unreachable through the daemon, and it is never called an answer.
            Waited::Answered {
                reply: Reply::Permission { .. },
                by,
            } => {
                close(
                    WireOutcome::Cancelled,
                    Decider {
                        kind: "gate".into(),
                        identity: "unavailable".into(),
                    },
                    format!(
                        "a permission's answer arrived from {by} for a question, which settles \
                     nothing; a question is settled by a choice, a note or words"
                    ),
                );
                Err(AskError::NotAnAnswer(
                    "a permission's answer arrived for it".into(),
                ))
            }
            Waited::TimedOut => {
                close(
                    WireOutcome::TimedOut,
                    Decider {
                        kind: "gate".into(),
                        identity: "timeout".into(),
                    },
                    format!(
                        "nobody answered within {}s (asked {}). This is not a decision, and it \
                     is not a declining: the question is still open.",
                        budget.as_secs(),
                        who.join(",")
                    ),
                );
                Err(AskError::Expired(
                    "the question was posted to the attached head and nobody answered before the \
                 deadline, so NOBODY has answered it. A deadline passing is not a decision, \
                 not a declining, and not a `chat later`: the question is still open."
                        .into(),
                ))
            }
            Waited::Cancelled { why } => {
                close(
                    WireOutcome::Cancelled,
                    Decider {
                        kind: "gate".into(),
                        identity: "interrupt".into(),
                    },
                    format!("the question was cancelled before anybody answered: {why}"),
                );
                Err(AskError::Unanswered(format!(
                    "the question was cancelled before anybody answered ({why}), so NOBODY has \
                 answered it and it is still open."
                )))
            }
        }
    }
}

/// The operator's home, for the shadow's read denylist.
fn home() -> std::path::PathBuf {
    std::env::var_os("HOME").map(Into::into).unwrap_or_default()
}

/// A relayed permission call as the main session's shadow is shown it.
fn relayed_call(
    req: &AdjudicationRequest,
    hub: &Arc<Hub>,
    subagent: Option<&SubagentAsk>,
    gate: Option<&letibot_sessionlog::pending_asks::AskerGate>,
) -> RelayedCall {
    let asker = subagent.map_or_else(|| hub.session_id(), |s| s.handle.clone());
    RelayedCall {
        req_id: req.id.clone(),
        role: None,
        asker,
        tool: req.tool.clone(),
        arguments: req.arguments.clone(),
        reading: req.baseline.clone(),
        view_read: view_read(req),
        gate: gate.cloned(),
        task: req.trail.operator_words().first().map(|u| u.text.clone()),
    }
}

/// The path, when `req` asks only to read one path outside the view: the read class, may-approve,
/// a card that offers the read-only rung, and nothing in the arguments but the path.
fn view_read(req: &AdjudicationRequest) -> Option<String> {
    let only_path = req.arguments.as_object().is_some_and(|o| o.len() == 1);
    let read = req.class.access == letibot_tools::schema::Access::Read
        && matches!(req.tier, letibot_tools::adjudicate::Tier::MayApprove)
        && req.options.iter().any(|o| o.id == "grant_ro");
    (only_path && read)
        .then(|| req.arguments.get("path")?.as_str().map(str::to_string))
        .flatten()
        // A path with a newline in it would write its own lines into the judge's brief.
        .filter(|p| !p.chars().any(char::is_control))
}

/// The answer as one word for the shadow's record: what the call did, or that nobody decided.
pub(crate) fn effect_of(outcome: &DecisionOutcome) -> &'static str {
    match outcome {
        DecisionOutcome::Selected { option_id }
            if option_id.starts_with("allow") || option_id.starts_with("grant") =>
        {
            "admit"
        }
        DecisionOutcome::Selected { .. } => "refuse",
        DecisionOutcome::Timeout => "timeout",
        DecisionOutcome::Cancelled => "cancelled",
        DecisionOutcome::Escalate { .. } | DecisionOutcome::Unavailable => "unavailable",
    }
}

/// The heads on a sibling session that may take this session's card: a person's or a chat's. A
/// bridge holds a `remote` head on every session it started, and that head speaks for its own
/// session only - a relay there files the card under the wrong session.
fn sibling_answerers(peer: &Arc<Hub>) -> Vec<String> {
    peer.deciding_heads_except_where("", crate::waiting::a_waiting_head)
}

/// The daemon's pending set and the main session's name, when `hub` has no deciding head of its
/// own and its cards go there. A main session is never escalated to itself.
fn escalation(
    hub: &Arc<Hub>,
) -> Option<(Arc<letibot_sessionlog::pending_asks::PendingAsks>, String)> {
    if !hub.deciding_heads().is_empty() {
        return None;
    }
    let set = hub.escalation()?;
    let main = set.main().filter(|m| !Arc::ptr_eq(m, hub))?;
    Some((set, format!("the main session {}", main.session_id())))
}

/// Where a permission card raised on one session's hub is shown besides that hub: the daemon's main
/// session it escalates to, or every sibling session with somebody at it. The one routing rule for
/// every engine's asks; the asking hub's own copy stays the caller's.
pub(crate) struct CardRoute {
    hub: Arc<Hub>,
    /// The pending set, when the asking session has no deciding head and its cards go there.
    set: Option<Arc<letibot_sessionlog::pending_asks::PendingAsks>>,
    /// The sibling sessions the card is relayed to, any that gained a head while it waited too.
    relaid: Vec<Arc<Hub>>,
    /// Who could answer when the card was raised.
    who: Vec<String>,
}

impl CardRoute {
    pub(crate) fn of(hub: &Arc<Hub>) -> CardRoute {
        let (mut who, set) = match escalation(hub) {
            Some((set, main)) => (vec![main], Some(set)),
            None => (hub.deciding_heads(), None),
        };
        // The operator's one head may be looking at a sibling session, so a card nobody here can
        // answer goes to every person's or chat's head on the daemon.
        let mut relaid = Vec::new();
        if who.is_empty() {
            for peer in hub.peer_hubs() {
                let there = sibling_answerers(&peer);
                if !there.is_empty() {
                    who.extend(there);
                    relaid.push(peer);
                }
            }
            who.sort();
            who.dedup();
        }
        CardRoute {
            hub: hub.clone(),
            set,
            relaid,
            who,
        }
    }

    /// Show `card` there as a relay, so its answer comes back to `sink` and not into another
    /// session's gate. `line` is what the oracle said of it; without one the annotator is asked
    /// about `call` beside the card.
    pub(crate) fn post(
        &self,
        card: &SessionEvent,
        sink: Arc<dyn AnswerSink>,
        line: Option<String>,
        call: Option<RelayedCall>,
    ) {
        for peer in &self.relaid {
            peer.post_relayed(card.clone(), sink.clone());
        }
        let Some(set) = &self.set else { return };
        let mut shown = relayed(card.clone(), &self.hub, set);
        let judged = line.is_some();
        if let (Some(_), SessionEvent::DecisionRequested { shadow, .. }) = (&line, &mut shown) {
            *shadow = line;
        }
        if set.post(shown, sink)
            && !judged
            && let Some(mut call) = call
        {
            call.role = set.asker(&call.asker).map(|a| a.role);
            set.annotate(call);
        }
    }

    /// Show `card` to a sibling session that gained a head since. An escalated card is for the main
    /// session's heads alone.
    pub(crate) fn look_again(&mut self, card: &SessionEvent, sink: &Arc<dyn AnswerSink>) {
        if self.set.is_some() {
            return;
        }
        for peer in self.hub.peer_hubs() {
            if sibling_answerers(&peer).is_empty()
                || self.relaid.iter().any(|h| Arc::ptr_eq(h, &peer))
            {
                continue;
            }
            if peer.post_relayed(card.clone(), sink.clone()) {
                self.relaid.push(peer);
            }
        }
    }

    /// Take the card off every screen it was relayed to, with the asker's own `closed`.
    pub(crate) fn close(&self, req_id: &str, closed: &SessionEvent, effect: &str) {
        if let Some(set) = &self.set {
            set.settle(req_id, closed.clone());
            if let Some(a) = set.annotator() {
                a.answered(req_id, effect);
            }
        }
        for peer in &self.relaid {
            peer.withdraw_relayed_with(req_id, closed.clone());
        }
    }
}

/// Whether a PERSON is sitting where this session's question card would be answered: the same
/// reading `Answers::ask_question` makes before it posts anything, narrowed to the heads a person is
/// at ([`crate::waiting::a_persons_head`]). A door that POSES a card and carries on without the
/// answer asks this first: a card nobody is at is not a question but a line that stopped working -
/// and a card in front of a program is worse.
pub(crate) fn a_person_can_answer(hub: &Arc<Hub>) -> bool {
    // `except` is the empty id, which no head has: the question is "would a person who may decide
    // get this card", and `can_decide` is part of it.
    if !hub
        .deciding_heads_except_where("", crate::waiting::a_persons_head)
        .is_empty()
    {
        return true;
    }
    // No head of its own: the card goes to the main session this one escalates to, if it has one.
    escalation(hub).is_some()
}

/// Why a relayed card has no always-allow rung, on the card where the rung would be.
pub const RELAYED_NO_DURABLE: &str = "no always-allow here: a rule from a queue session's ask \
                                      would cover the whole box";

/// A relayed permission card without its durable rung: the rule it writes is box-wide, and the
/// ask is a queue session's. The session rung stays, and lands on the asking session's gate.
fn without_durable(mut card: SessionEvent) -> SessionEvent {
    if let SessionEvent::DecisionRequested {
        options,
        options_note,
        ..
    } = &mut card
        && options.iter().any(|o| o.kind == OptionKind::AllowAlways)
    {
        options.retain(|o| o.kind != OptionKind::AllowAlways);
        *options_note = match options_note.trim() {
            "" => RELAYED_NO_DURABLE.to_string(),
            had => format!("{had} · {RELAYED_NO_DURABLE}"),
        };
    }
    card
}

/// A relayed queue session's card: its session rungs are kept at the queue's scope, so the card
/// says so on every one of them.
fn queue_scoped(mut card: SessionEvent) -> SessionEvent {
    use letibot_tools::grant_ledger::QUEUE_SCOPE_NOTE;
    if let SessionEvent::DecisionRequested {
        options,
        options_note,
        ..
    } = &mut card
        && options.iter().any(|o| o.kind == OptionKind::AllowSession)
    {
        for o in options
            .iter_mut()
            .filter(|o| o.kind == OptionKind::AllowSession)
        {
            o.label = queue_label(&o.label);
        }
        let note = format!("a session answer here {QUEUE_SCOPE_NOTE}");
        *options_note = match options_note.trim() {
            "" => note,
            had => format!("{had} · {note}"),
        };
    }
    card
}

/// A session rung's label, said of the queue.
fn queue_label(label: &str) -> String {
    let base = label
        .replace(" (for the rest of the session)", "")
        .replace("Let this session", "Let this project's review queue")
        .replace("this session", "this project's review queue");
    format!("{base} - {}", letibot_tools::grant_ledger::QUEUE_SCOPE_NOTE)
}

/// Whether `reply` picks a durable rung of `req`, which a relayed card never offers.
fn durable_reply(req: &AdjudicationRequest, reply: &Reply) -> bool {
    matches!(reply, Reply::Permission { option_id, .. }
        if req.option(option_id).is_some_and(|o| o.kind == ToolOptionKind::AllowAlways))
}

/// The copy of `card` the main session shows: it names the asking session when the card did not
/// already name a subagent, so the head says whose ask it is.
fn relayed(
    mut card: SessionEvent,
    hub: &Arc<Hub>,
    set: &letibot_sessionlog::pending_asks::PendingAsks,
) -> SessionEvent {
    let root = set.main().map(|m| m.session_id()).unwrap_or_default();
    if let SessionEvent::DecisionRequested { subagent, .. } = &mut card {
        let ask = subagent.get_or_insert_with(|| SubagentAsk {
            handle: hub.session_id(),
            task: String::new(),
            root: String::new(),
            ..Default::default()
        });
        ask.root = root;
        if let Some(asker) = set.asker(&ask.handle) {
            return letibot_sessionlog::pending_asks::named(card, &asker);
        }
    }
    card
}

/// The wire's answer, as the tool's own shape. A field-by-field copy and not a `From`
/// neither crate may learn about the other, and the daemon is the place they meet.
fn to_tool_answer(a: &letibot_sessionlog::question::QuestionAnswer) -> QuestionAnswer {
    QuestionAnswer {
        option: a.option,
        note: a.note.clone(),
        free: a.free.clone(),
        abstain: a.abstain,
    }
}

/// The `DecisionRequested` a question is posed as. `choices` and not `options`
fn pose_question(req_id: &str, q: &Question, deadline_ms: u64) -> SessionEvent {
    SessionEvent::DecisionRequested {
        write_targets: Vec::new(),
        edits: Vec::new(),
        req_id: req_id.into(),
        kind: "question".into(),
        call_id: None,
        // A question is not a gate: nothing about a declaration asks for it, and a card that
        // drew an access class here would be claiming one.
        access: String::new(),
        summary: q.text.clone(),
        target: String::new(),
        detail: String::new(),
        options: Vec::new(),
        // A question has no adjudication ladder, so there is no rung to have left off.
        options_note: String::new(),
        // The model's default is on the card, so a person who comes back to it knows what
        // happens at the deadline: that choice is taken, not nothing.
        choices: q
            .options
            .iter()
            .enumerate()
            .map(|(i, o)| {
                // A verb is said on the key, because pressing it does more than answer: this is
                // the one place the person learns what their keystroke will run.
                let said = match q.verb(i) {
                    Some(v) => format!("{o} · runs `{v}`"),
                    None => o.clone(),
                };
                match q.default == Some(i) {
                    true => format!("{said} (default)"),
                    false => said,
                }
            })
            .collect(),
        because: match q.default {
            Some(_) if q.because.is_empty() => {
                "if nobody answers by the deadline, the default is taken".into()
            }
            Some(_) => format!(
                "{} · if nobody answers by the deadline, the default is taken",
                q.because
            ),
            None => q.because.clone(),
        },
        advice: None,
        subagent: None,
        shadow: None,
        deadline: Some(deadline_ms),
        on_timeout: WireOnTimeout::Deny,
    }
}

/// The `DecisionAnswered` that takes a question off the head's screen.
fn close_question(req_id: &str, outcome: WireOutcome, by: Decider, basis: String) -> SessionEvent {
    SessionEvent::DecisionAnswered {
        req_id: req_id.into(),
        outcome,
        by,
        basis,
        late: false,
    }
}

/// Why nobody could be asked, in the words a question needs rather than a gate's.
/// [`no_head`] says the gate fails closed - nothing ran and nothing changed. A question
/// never had anything to run, so what a model needs told is the other half
fn no_head_for_a_question() -> String {
    "no head that can answer is attached to this session, so NOBODY was asked and nobody \
     answered. This is not a refusal and it is not permission to proceed on an \
     assumption: the question is still open. State the assumption you would have to make, \
     and stop, or take the path that does not need the answer."
        .to_string()
}

/// A question's request id: `q-<session>-<n>`, recognisable as a question's in a log where every
/// other id begins `adj-`, and unique for as long as anything remembers ids - which is longer
/// than one daemon's life.
///
/// `n` is this process's clock plus its own count, and the clock is in it for a reason: head-api
/// files the cards it has answered by `(session, req_id)` and outlives the daemon that raised
/// them, so a count that restarts at 1 hands a resumed session an id the daemon before it asked
/// with, and the new card is read as one already answered - nobody is asked and the wait hangs.
/// A later daemon reads a later clock, so its numbers start above the earlier one's: reaching one
/// would take a question per nanosecond of restart gap, or a clock stepped back by years. One run
/// of digits, because `a_siblings_card` takes everything before the last `-` for the asker.
fn question_id(session_id: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    /// This daemon's clock, read once: the first question fixes it, and every one after it is
    /// above it. A re-exec is a new image, so it reads its own.
    static START_NS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let n = START_NS.get_or_init(unix_nanos) + ASKED.fetch_add(1, Ordering::Relaxed) + 1;
    format!("q-{session_id}-{n}")
}

/// Whitespace-collapsed, so a multi-line rendering travels as one `basis` line.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One question and the answer it got, as the daemon's own questioner saw them.
#[derive(Debug, Clone)]
pub struct Asked {
    /// The question as it was posed, options and all - where a chosen option's text is read.
    pub question: Question,
    /// What the person said.
    pub answer: QuestionAnswer,
    /// Who said it: the same identity the gate records as `human:<who>`.
    pub by: String,
}

/// Where a questioner records the exchange it just carried. `None` is an empty slot. One
/// slot and not a queue: a session runs one tool call at a time on its worker, so a second
/// exchange cannot start before the first is written down.
pub type AskLog = Arc<Mutex<Option<Asked>>>;

/// The questioner a session with a head is given. It posts the question to the head and
/// waits on the answer frame the head already had, and holds nothing of its own
pub struct HeadQuestioner {
    hub: Arc<Hub>,
    answers: Arc<Answers>,
    budget: Duration,
    asked: Option<AskLog>,
    /// Where a taken default is written down: `AUTO-DECISIONS.md` at the top of the
    /// repository this is in, when it is in one. See [`auto_decision`].
    workspace: Option<std::path::PathBuf>,
    /// What the last answer's option ran as the operator's own verb. One slot, for the reason
    /// `asked` is one: a session runs one tool call at a time on its worker.
    ran: Mutex<Option<String>>,
}

impl HeadQuestioner {
    pub fn new(hub: Arc<Hub>, answers: Arc<Answers>) -> HeadQuestioner {
        HeadQuestioner {
            hub,
            answers,
            budget: ANSWER_BUDGET,
            asked: None,
            workspace: None,
            ran: Mutex::new(None),
        }
    }

    /// The session's workspace, where a taken default is logged.
    pub fn with_workspace(mut self, workspace: impl Into<std::path::PathBuf>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// Where the exchange is recorded for the session to write down. `None` - the default -
    /// is a questioner asked by a test that only wants the question asked.
    pub fn with_ask_log(mut self, asked: AskLog) -> Self {
        self.asked = Some(asked);
        self
    }
}

impl Questioner for HeadQuestioner {
    fn ask(&self, q: &Question) -> Result<(QuestionAnswer, String), AskError> {
        // Before the card is posted: an option offering a verb nobody could type is a promise
        // the whole ask cannot keep, and the answer would arrive too late to say so.
        if let Some(why) = untypeable_verb(q) {
            return Err(AskError::Unaskable(why));
        }
        *self.ran.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let got = self
            .answers
            .ask_question(&self.hub, q, q.timeout.unwrap_or(self.budget))?;
        if let Some(said) = self.run_their_verb(q, &got.0, &got.1) {
            *self.ran.lock().unwrap_or_else(|e| e.into_inner()) = Some(said);
        }
        // Recorded on the way past, and only an answer. Every `Err` arm of `ask_question` is
        // *nobody answered*, and a refusal is not a person's utterance. Whether the tool then
        // accepts the answer is the tool's own call, and the round loop asks the result.
        if let Some(log) = &self.asked {
            *log.lock().unwrap_or_else(|e| e.into_inner()) = Some(Asked {
                question: q.clone(),
                answer: got.0.clone(),
                by: got.1.clone(),
            });
        }
        Ok(got)
    }

    fn take_verb_run(&self) -> Option<String> {
        self.ran.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// The same shape [`HeadAdjudicator::describe`] gives, and read for the same reason
    /// *reachable* is a fact about right now, and a line claiming a head for a session with none
    /// would be the disclosure claiming a safety property the session has not got.
    fn describe(&self) -> String {
        let heads = self.hub.deciding_heads();
        if heads.is_empty() {
            return format!(
                "asked at the head — none attached right now, so every `ask_user_question` \
                 call refuses with not_run (deadline {}s)",
                self.budget.as_secs()
            );
        }
        format!(
            "asked at the head: {} (deadline {}s)",
            heads.join(", "),
            self.budget.as_secs()
        )
    }

    fn defaulted(&self, q: &Question, waited: Duration) -> Option<String> {
        let ws = self.workspace.as_deref()?;
        let said = auto_decision(ws, &self.hub.session_id(), q, waited, unix_millis());
        self.hub.warn("auto_decision", said.clone());
        Some(said)
    }
}

impl HeadQuestioner {
    /// The chosen option's operator verb, queued as the command the person's own keystroke
    /// would have produced - never run here, since this thread is the worker inside the turn.
    /// `None` covers a typed answer, an abstention and a default taken on silence alike.
    fn run_their_verb(&self, q: &Question, a: &QuestionAnswer, by: &str) -> Option<String> {
        let i = a.option?;
        let line = q.verb(i)?;
        let label = q.options.get(i).map(|s| s.as_str()).unwrap_or("");
        let cmd = line.trim().trim_start_matches('/').trim().to_string();
        // A seat that is not a person cannot type the operator's verb, even when it is the
        // seat that answered the card - a model driving a bridge seat may not approve its own
        // review by answering its own question.
        if letibot_sessionlog::is_agent_identity(by) {
            return Some(format!(
                "option {i} ({label:?}) carried `{line}`, and it was NOT run: the answer came \
                 from `{by}`, which is not the operator's own seat. Only a person's keystroke \
                 runs an operator verb, so nothing ran and nothing has changed."
            ));
        }
        let kind = letibot_sessionlog::hub::CommandKind::Slash { line: cmd.clone() };
        if !self
            .hub
            .submit_daemon(by.to_string(), format!("answer-{i}"), kind)
        {
            return Some(format!(
                "option {i} ({label:?}) carried `{line}`, and it was NOT run: this session's \
                 command queue is closed, so nothing was changed."
            ));
        }
        Some(format!(
            "their keystroke: choosing that option typed `{line}` for them, and it is queued as \
             their own command - it runs when this turn ends, and its answer is the `/{cmd}` \
             reply on this session's log. It is their act and not yours: do not run it \
             yourself, do not ask again, and do not say you did it."
        ))
    }
}

/// The first option whose verb the operator could not type, in the words that refuse the ask. The
/// verb's namespace is the daemon's own `Slash::parse` - the one vocabulary the queued line meets:
/// a host-side verb (`read`) or a builtin's (`todo`) is refused now, not after the keystroke.
fn untypeable_verb(q: &Question) -> Option<String> {
    for i in 0..q.options.len() {
        let Some(verb) = q.verb(i) else { continue };
        let line = verb.trim().trim_start_matches('/').trim();
        if matches!(
            crate::slash::Slash::parse(line),
            crate::slash::Slash::Unknown { .. }
        ) {
            let word = line.split_whitespace().next().unwrap_or("");
            let label = q.options.get(i).map(|s| s.as_str()).unwrap_or("");
            return Some(format!(
                "option {i} ({label:?}) carries `{verb}`, and `{word}` is no verb the operator can \
                 type at this daemon. Offer `{label}` with no verb, or name a verb of the ones they \
                 type themselves - `/queue`, `/gate`, `/nag`, `/tools`. Nothing was asked."
            ));
        }
    }
    None
}

/// The log is never committed: a line in the repository's own `.gitignore`, added once, so
/// every clone and worktree of it ignores the file.
fn ignore_locally(top: &std::path::Path) {
    let ignore = top.join(".gitignore");
    let had = std::fs::read_to_string(&ignore).unwrap_or_default();
    if had
        .lines()
        .any(|l| matches!(l.trim(), "AUTO-DECISIONS.md" | "/AUTO-DECISIONS.md"))
    {
        return;
    }
    let sep = if had.is_empty() || had.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let _ = std::fs::write(&ignore, format!("{had}{sep}/AUTO-DECISIONS.md\n"));
}

/// A default taken, written down. In a repository: an entry appended to `AUTO-DECISIONS.md`
/// at its top, naming the commit, the question, every option and the one taken.
pub fn auto_decision(
    workspace: &std::path::Path,
    session: &str,
    q: &Question,
    waited: Duration,
    at_ms: u64,
) -> String {
    let Some(d) = q.default.and_then(|d| q.options.get(d)) else {
        return String::new();
    };
    let options = q
        .options
        .iter()
        .map(|o| format!("\"{o}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let summary = format!(
        "nobody answered \"{}\" within {}s, so the model's default \"{d}\" was taken (options: \
         {options})",
        q.text,
        waited.as_secs()
    );
    let git = crate::mergequeue::git::git;
    let Ok(top) = crate::mergequeue::git::repo_root(workspace) else {
        return format!("{summary} — not a repository here, so this note is the only record");
    };
    let commit = git(&top, &["rev-parse", "--short", "HEAD"])
        .map(|c| c.trim().to_string())
        .unwrap_or_else(|_| "no commit".into());
    let branch = git(&top, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|b| b.trim().to_string())
        .unwrap_or_default();
    let repo = top
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| top.display().to_string());
    let file = top.join("AUTO-DECISIONS.md");
    ignore_locally(&top);
    let mut entry = String::new();
    if !file.exists() {
        entry.push_str(
            "# Auto-decisions\n\nQuestions nobody answered in time, and the default the model \
             took. Review them.\n",
        );
    }
    entry.push_str(&format!(
        "\n## {} · {session}\n\n- repo: {repo} @ {commit} ({branch})\n- question: {}\n",
        crate::subagent_record::utc(at_ms),
        q.text
    ));
    if !q.because.is_empty() {
        entry.push_str(&format!("- because: {}\n", q.because));
    }
    entry.push_str("- options:\n");
    for (i, o) in q.options.iter().enumerate() {
        let mark = if q.default == Some(i) {
            " ← taken"
        } else {
            ""
        };
        entry.push_str(&format!("  - {o}{mark}\n"));
    }
    entry.push_str(&format!(
        "- default taken: {d} — nobody answered within {}s\n",
        waited.as_secs()
    ));
    use std::io::Write as _;
    let wrote = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| f.write_all(entry.as_bytes()));
    match wrote {
        Ok(()) => format!(
            "{summary} — logged in {} at {repo} @ {commit}",
            file.display()
        ),
        Err(e) => format!(
            "{summary} — at {repo} @ {commit}; {} could not be written ({e})",
            file.display()
        ),
    }
}

/// The questioner the intent wiring is given, whose head arrives with the gate. The order
/// is forced
pub struct SlotQuestioner(pub Arc<Mutex<Option<Arc<dyn Questioner>>>>);

impl Questioner for SlotQuestioner {
    fn ask(&self, q: &Question) -> Result<(QuestionAnswer, String), AskError> {
        let head = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match head {
            Some(h) => h.ask(q),
            None => Headless.ask(q),
        }
    }

    fn defaulted(&self, q: &Question, waited: Duration) -> Option<String> {
        let head = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        head.and_then(|h| h.defaulted(q, waited))
    }

    fn take_verb_run(&self) -> Option<String> {
        let head = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        head.and_then(|h| h.take_verb_run())
    }

    fn describe(&self) -> String {
        let head = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match head {
            Some(h) => h.describe(),
            None => Headless.describe(),
        }
    }
}

impl Answers {
    /// Keep the ask as expired, so an answer that is late is refused with what happened. Bounded:
    /// the oldest record goes with its slot. Locks in one order, `expired` then `slots`.
    fn expire(&self, req_id: &str, at_ms: u64, told: &str) {
        let mut order = self.expired.lock().unwrap_or_else(|e| e.into_inner());
        while order.len() >= EXPIRED_KEEP {
            if let Some(old) = order.pop_front() {
                self.lock().remove(&old);
            }
        }
        order.push_back(req_id.to_string());
        self.lock().insert(
            req_id.to_string(),
            Slot::Expired {
                at_ms,
                told: told.to_string(),
            },
        );
    }
}

/// The sentence a late answer to `req_id` is refused with: when the ask expired, and what the asker
/// was told - the decision's own basis, which is in the model's result word for word.
fn expired_saying(req_id: &str, at_ms: u64, told: &str) -> String {
    format!(
        "{REJECT_EXPIRED_DECISION} - `{req_id}` expired at {}: nobody answered before the \
         deadline, and the call ended there without running. The model was told: {told}",
        crate::subagent_record::utc(at_ms)
    )
}

#[cfg(test)]
impl Answers {
    /// Puts a slot in `Waiting` without going through [`Answers::ask`], which blocks on the
    /// answer. Lets a test drive [`AnswerSink::answer`] and [`AnswerSink::expired`] directly.
    pub fn pose_slot_for_test(&self, req_id: &str) {
        self.lock().insert(req_id.to_string(), Slot::Waiting);
    }
}

impl AnswerSink for Answers {
    fn answer(&self, req_id: &str, identity: &str, reply: &Reply) -> bool {
        let mut g = self.lock();
        let Some(slot) = g.get_mut(req_id) else {
            // Nothing is waiting, and nothing here let a deadline pass on it: input from nowhere.
            return false;
        };
        if !matches!(slot, Slot::Waiting) {
            // The ask is already settled - another head answered it, an interrupt cancelled it, or
            // its deadline passed - and the close is still on its way to this hub. Refuse, exactly
            // as after the close lands: never an answer laid over the one that settled the ask,
            // which would grant twice from a card the asker has already acted on.
            return false;
        }
        *slot = Slot::Answered {
            reply: reply.clone(),
            by: identity.to_string(),
        };
        drop(g);
        self.cv.notify_all();
        true
    }

    fn expired(&self, req_id: &str) -> Option<String> {
        let g = self.lock();
        match g.get(req_id) {
            Some(Slot::Expired { at_ms, told }) => Some(expired_saying(req_id, *at_ms, told)),
            // Settled by another head before this answer landed. Begins with
            // REJECT_UNKNOWN_DECISION so the TUI reads it as "decision gone" and does not put the
            // card back.
            Some(Slot::Answered { by, .. }) => Some(format!(
                "{REJECT_UNKNOWN_DECISION}: already answered by {by}; this answer settled \
                 nothing and granted nothing"
            )),
            _ => None,
        }
    }

    fn cancel(&self, why: &str) {
        let mut g = self.lock();
        for slot in g.values_mut() {
            if matches!(slot, Slot::Waiting) {
                *slot = Slot::Cancelled {
                    why: why.to_string(),
                };
            }
        }
        drop(g);
        self.cv.notify_all();
    }

    fn describe(&self) -> String {
        "an attached head, over the session socket".into()
    }
}

/// Turn a head's reply into the decision the gate reads. A permission names an option the
/// request offered; anything else is `Unavailable`, which [`letibot_tools::AskAdjudicator`]
/// checks again.
fn settle(
    req: &AdjudicationRequest,
    reply: &Reply,
    by: &str,
    latency_ms: u64,
) -> AdjudicationDecision {
    match reply {
        // The glob is not read here: a pattern is not part of a decision, only `AllowAlways`
        // writes one, and `Answers::take_pattern` is where it is picked up.
        Reply::Permission {
            option_id, note, ..
        } => {
            // A program's answer is filed as an agent's: `human:` is read downstream as a person
            // having seen the card, and a bridge seat is not one.
            let agent = letibot_sessionlog::is_agent_identity(by);
            let who = if agent {
                format!("the agent seat `{by}` (not the operator)")
            } else {
                by.to_string()
            };
            AdjudicationDecision {
                request_id: req.id.clone(),
                outcome: DecisionOutcome::Selected {
                    option_id: option_id.clone(),
                },
                by: if agent {
                    format!("agent:{}", by.trim_start_matches("agent:"))
                } else {
                    format!("human:{by}")
                },
                // The operator's own words reach the model: `deny_and_tell` promises to tell the model
                // why, so the basis carries the note and not only which button was pressed.
                basis: match note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                    Some(why) => format!("{who} chose `{option_id}` at the head: \"{why}\""),
                    // A `deny_and_tell` with nothing typed is a denial with no reason given, and
                    // says so rather than implying one was.
                    None if option_id == "deny_and_tell" => format!(
                        "{who} chose `{option_id}` at the head, without saying why — the \
                         reason is typed after the option id, as `deny_and_tell <why>`"
                    ),
                    None => format!("{who} chose `{option_id}` at the head"),
                },
                latency_ms,
                grant_at: None,
            }
        }
        // Not the person's decision: nobody chose an option. `by` says who decided, and here
        // nothing did.
        Reply::Question(_) => AdjudicationDecision {
            request_id: req.id.clone(),
            outcome: DecisionOutcome::Unavailable,
            by: "gate:unavailable".into(),
            basis: format!(
                "a question's answer arrived from {by} for a permission, which settles \
                 nothing; a permission is answered by option id"
            ),
            latency_ms,
            grant_at: None,
        },
    }
}

/// The sentence a gate gets when nobody at the head can answer: the card waited out its whole
/// expiry with no head attached. A fact, not a policy - and for a subagent a different fact, told
/// differently
fn no_head(subagent: Option<&SubagentAsk>, budget: Duration) -> String {
    let secs = budget.as_secs();
    let Some(s) = subagent else {
        return format!(
            "the approval timed out: no head that can answer was attached to this session for the \
             {secs}s the card was open, so nobody was asked and nobody decided. The gate fails \
             closed: nothing ran and nothing changed. Attach a head, or run this seat in a foreground \
             terminal where the console adjudicator can reach a person; then {ASK_AGAIN}."
        );
    };
    let task = if s.task.is_empty() {
        String::new()
    } else {
        format!(" — `{}`", s.task)
    };
    format!(
        "the approval timed out: this is subagent `{}`'s call{task}, and its card belongs on session \
         `{}`: the root of its tree, which is the only session in a subagent tree with a head to \
         draw it (a child has none of its own). No head that can answer was attached there for the \
         {secs}s the card was open, so nobody was asked and nobody decided. The gate fails closed: \
         nothing ran and nothing changed. Attaching a head to that session is the operator's move; \
         the subagent's is to STOP AND REPORT this call rather than retry it — a retry reaches \
         the same unattended session.",
        s.handle, s.root
    )
}

/// The `DecisionRequested` a head renders. `subagent` is carried straight onto the card: a
/// child's gate posts its card to the tree's root, and a card that arrived there unlabelled
/// would be answered for the wrong thing.
fn pose(
    req: &AdjudicationRequest,
    deadline_ms: u64,
    subagent: Option<&SubagentAsk>,
) -> SessionEvent {
    SessionEvent::DecisionRequested {
        req_id: req.id.clone(),
        subagent: subagent.cloned(),
        kind: match req.kind {
            RequestKind::Permission => "permission".into(),
            RequestKind::Question => "question".into(),
        },
        call_id: Some(req.call_id.clone()),
        // The tool's declared access, so the card can say why it is asking: the headline names
        // the declaration and `detail` is layer A's reading of the action.
        access: req.class.access.as_str().to_string(),
        // The question, and nothing else, on the line the operator reads first. These three
        // stay separate strings, or the command goes missing from the middle of four registers.
        summary: req.summary.clone(),
        target: req.target.clone(),
        detail: req.baseline.clone(),
        // What the call writes, taken off the request's own `reading` so the card and layer A's
        // line cannot disagree. The model is not told - `brief` is what it sees, and it wrote
        // the script - so this is the operator's, which is the cheaper claim besides.
        write_targets: req
            .reading
            .as_ref()
            .map(|b| {
                b.write_targets
                    .iter()
                    .map(|w| letibot_sessionlog::event::WriteTarget {
                        path: w.path().to_string(),
                        unresolved: !w.resolved(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        // The diff the call would apply, worked out by the gate from the file as it is now.
        edits: req.preview.clone(),
        options: req.options.iter().map(wire_option).collect(),
        // What the ladder left off, and why, verbatim from the gate: the rung and the sentence
        // explaining its absence are one fact, and a head that composed the sentence would be
        // re-deriving which refusal applied.
        options_note: req.options_note.clone().unwrap_or_default(),
        // A permission has no plain-text choices. `ask_user_question` fills these
        // and it goes through the same seam.
        choices: Vec::new(),
        because: req.boundary_facts.first().cloned().unwrap_or_default(),
        // Verbatim from the request the model was asked about, not re-derived: a head that
        // reconstructed the verdict would render a guess about what the oracle said.
        advice: req.advice.as_ref().map(|a| WireAdvice {
            consulted: a.consulted,
            would: a.would.to_string(),
            by: a.by.clone(),
            basis: a.basis.clone(),
            cites: a.cites.clone(),
            // `as_str` and not the debug name, because this is the same string the corpus
            // column `oracle_reading` stores, and one vocabulary with two destinations drifts.
            unsure: a.unsure.map(|k| k.as_str().to_string()),
            latency_ms: a.latency_ms,
        }),
        shadow: None,
        deadline: Some(deadline_ms),
        on_timeout: wire_timeout(req.on_timeout),
    }
}

/// The timeout a head acts on when nobody answers, as the wire's own word. `AgentDecides` is the
/// head's `Ask`: this build never sets it from `request_for`, and a card that said `Ask` for `Deny`
/// would wait for somebody who was never asked.
fn wire_timeout(t: OnTimeout) -> WireOnTimeout {
    match t {
        OnTimeout::Deny => WireOnTimeout::Deny,
        OnTimeout::Allow => WireOnTimeout::Allow,
        OnTimeout::AgentDecides => WireOnTimeout::Ask,
    }
}

/// The `DecisionAnswered` that takes it off the head's screen, however it ended.
fn close(req: &AdjudicationRequest, d: &AdjudicationDecision) -> SessionEvent {
    let outcome = match &d.outcome {
        DecisionOutcome::Selected { option_id } => WireOutcome::Selected {
            option_id: option_id.clone(),
        },
        DecisionOutcome::Timeout => WireOutcome::TimedOut,
        // `Escalate` and `Unavailable` are not outcomes the wire has, and `Cancelled` is the
        // honest mapping: the request is off the screen and nobody selected anything. The
        // `basis` carries which it was.
        _ => WireOutcome::Cancelled,
    };
    SessionEvent::DecisionAnswered {
        req_id: req.id.clone(),
        outcome,
        // The decider says who it is and this does not guess: `d.by` is already `kind:identity`
        // so it is split rather than re-derived.
        by: split_decider(&d.by),
        basis: d.basis.clone(),
        late: false,
    }
}

/// `kind:identity` into its two halves. A `by` with no colon is all kind and no identity, and
/// an empty identity renders as nothing rather than as an empty quoted name.
fn split_decider(by: &str) -> Decider {
    match by.split_once(':') {
        Some((kind, identity)) => Decider {
            kind: kind.to_string(),
            identity: identity.to_string(),
        },
        None => Decider {
            kind: by.to_string(),
            identity: String::new(),
        },
    }
}

fn wire_option(o: &letibot_tools::adjudicate::DecisionOption) -> DecisionOption {
    DecisionOption {
        option_id: o.id.clone(),
        label: o.label.clone(),
        kind: match o.kind {
            ToolOptionKind::AllowOnce => OptionKind::AllowOnce,
            ToolOptionKind::AllowSession => OptionKind::AllowSession,
            ToolOptionKind::AllowAlways => OptionKind::AllowAlways,
            ToolOptionKind::Deny => OptionKind::RejectOnce,
            ToolOptionKind::DenyAndTell => OptionKind::RejectAlways,
        },
    }
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Nanoseconds since the epoch, which is what a question id's number starts from: only the order
/// of two daemon starts matters there, and a restart is milliseconds after the daemon it replaces.
fn unix_nanos() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// The adjudicator that asks whoever is looking at the session. It holds the call the way
/// `ConsoleAdjudicator` does - a pending decision is a visible row not a held connection
pub struct HeadAdjudicator {
    hub: Arc<Hub>,
    answers: Arc<Answers>,
    budget: Duration,
    /// What the last request rendered to, for [`Adjudicator::last_brief`] and so for the corpus
    /// row's `shown`: a person is shown the brief, and recording it keeps the trail honest for
    /// a human adjudicator as well as a model one.
    shown: Mutex<Option<String>>,
    /// The glob the operator typed with the last answer, for [`Adjudicator::last_pattern`], and
    /// whether it is bounded. `None` when they typed none: *use the pattern derived from the call*.
    pattern: Mutex<Option<(String, bool)>>,
    /// This session's own gate, for a judge of its relayed asks.
    gate: Option<letibot_sessionlog::pending_asks::AskerGate>,
    /// What a session with no head attached does with a call that would be a card: the operator's
    /// `[automode] unattended`. `Review` waits for a head, as a card always has.
    unattended: crate::leticode_config::Unattended,
}

impl HeadAdjudicator {
    pub fn new(hub: Arc<Hub>, answers: Arc<Answers>) -> HeadAdjudicator {
        HeadAdjudicator {
            hub,
            answers,
            budget: ANSWER_BUDGET,
            shown: Mutex::new(None),
            pattern: Mutex::new(None),
            gate: None,
            unattended: crate::leticode_config::Unattended::Review,
        }
    }

    /// The operator's `[automode] unattended`: what this session does when nobody can answer.
    pub fn with_unattended(mut self, u: crate::leticode_config::Unattended) -> Self {
        self.unattended = u;
        self
    }

    /// The asking session's rules and workspace, carried on its relayed calls.
    pub fn with_gate(mut self, gate: letibot_sessionlog::pending_asks::AskerGate) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// The ask itself, with the caller's own attribution. `None` is this session's own call
    /// `Some` is a subagent's, posted to the session whose head this is.
    pub fn decide_as(
        &self,
        req: &AdjudicationRequest,
        subagent: Option<&SubagentAsk>,
        gate: Option<&letibot_sessionlog::pending_asks::AskerGate>,
    ) -> AdjudicationDecision {
        *self.shown.lock().unwrap_or_else(|e| e.into_inner()) = Some(req.brief());
        // Cleared before the ask, not after: a pattern left over from the previous answer
        // would be applied to this one, which is a rule the operator did not write for a call
        // they were not looking at when they typed it.
        *self.pattern.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let d = self
            .answers
            .ask(&self.hub, req, self.budget, subagent, gate, self.unattended);
        *self.pattern.lock().unwrap_or_else(|e| e.into_inner()) =
            self.answers.take_pattern(&req.id);
        d
    }
}

impl Adjudicator for HeadAdjudicator {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        self.decide_as(req, None, self.gate.as_ref())
    }

    fn describe(&self) -> String {
        let heads = self.hub.deciding_heads();
        if heads.is_empty() {
            // Read, not assumed: a banner that said "a head decides" for a session with no head
            // would be the disclosure claiming a safety property the session has not got.
            return format!(
                "a head over the session socket: none attached right now, so a gated call waits \
                 up to {}s for one and then refuses with not_run (a head that attaches meanwhile \
                 sees the card)",
                self.budget.as_secs()
            );
        }
        format!(
            "asked at the head: {} (deadline {}s)",
            heads.join(", "),
            self.budget.as_secs()
        )
    }

    fn last_pattern(&self) -> Option<String> {
        self.pattern
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(p, _)| p.clone())
    }

    fn last_pattern_bounded(&self) -> bool {
        self.pattern
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|(_, b)| *b)
    }

    fn last_brief(&self) -> Option<String> {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// A subagent's gate, asking the head at the root of its tree.
pub struct SubagentAdjudicator {
    /// Who is asking: the child's handle, its task, and the root it belongs to.
    child: SubagentAsk,
    /// The tree's answer path, when there is one.
    head: Option<HeadAdjudicator>,
    /// The child's own gate, never the root's: a relayed read is judged by the asker's rules.
    gate: Option<letibot_sessionlog::pending_asks::AskerGate>,
}

impl SubagentAdjudicator {
    pub fn new(child: SubagentAsk, head: Option<HeadAdjudicator>) -> SubagentAdjudicator {
        SubagentAdjudicator {
            child,
            head,
            gate: None,
        }
    }

    pub fn with_gate(mut self, gate: letibot_sessionlog::pending_asks::AskerGate) -> Self {
        self.gate = Some(gate);
        self
    }

    /// No head-wired adjudicator in this tree, said as the fact it is. `by` is `gate:no-head`
    /// the word the root's own no-head refusal uses, because it is the same fact one level
    /// over.
    fn no_path(&self) -> String {
        let task = if self.child.task.is_empty() {
            String::new()
        } else {
            format!(" — `{}`", self.child.task)
        };
        format!(
            "this is subagent `{}`'s call{task}, and there is nobody to ask: its card would be \
             posted to session `{}`, the root of its tree, and that session has no head-wired \
             adjudicator at all — so there is no head to reach at any depth up to the root. \
             The gate fails closed: nothing ran and nothing changed. The child should STOP AND \
             REPORT this call rather than retry it: a retry finds the same empty tree. A root \
             that does have one (`--adjudicator head`, or `model` with no oracle answer) is the \
             configuration this ask needs.",
            self.child.handle, self.child.root
        )
    }
}

impl Adjudicator for SubagentAdjudicator {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        match &self.head {
            Some(head) => head.decide_as(req, Some(&self.child), self.gate.as_ref()),
            None => AdjudicationDecision::unavailable(req, "gate:no-head", &self.no_path()),
        }
    }

    /// Never starts with `none`: that prefix is the harness's own signal for *nobody reachable
    /// refuse to open a gated session*, and a subagent does have a decider - the ruleset it
    /// inherited. What reaches this adjudicator is only what that ruleset left as `ask`.
    fn describe(&self) -> String {
        match &self.head {
            Some(_) => format!(
                "subagent `{}` — its asks surface at the head over session `{}`, the root of \
                 its tree; the inherited permission rules decide the rest",
                self.child.handle, self.child.root
            ),
            None => format!(
                "subagent `{}` — no head-wired adjudicator in its tree, so an ask fails \
                 closed (session `{}` is the root it would have been posted to)",
                self.child.handle, self.child.root
            ),
        }
    }
}

/// The model decides; when it cannot, the person does. This forwards to the model and, when
/// the answer means nobody decided - `Timeout` or `Unavailable` - asks the person instead.
/// A `Cancelled` decision is not forwarded
pub struct EscalateOnTimeout {
    inner: Arc<dyn Adjudicator>,
    human: Arc<dyn Adjudicator>,
}

impl EscalateOnTimeout {
    pub fn new(inner: Arc<dyn Adjudicator>, human: Arc<dyn Adjudicator>) -> Self {
        EscalateOnTimeout { inner, human }
    }
}

impl Adjudicator for EscalateOnTimeout {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        let d = self.inner.decide(req);
        match d.outcome {
            DecisionOutcome::Timeout | DecisionOutcome::Unavailable => {
                let mut h = self.human.decide(req);
                // The record keeps both facts: the person decided, and they were asked because
                // the guard did not answer. Only the first would read as a person overruling a
                // model that never spoke.
                h.basis.push_str(&format!(" {}", d.basis));
                h
            }
            _ => d,
        }
    }

    fn describe(&self) -> String {
        format!(
            "{}, and when it cannot answer in time, the person at the head",
            self.inner.describe()
        )
    }

    fn last_pattern(&self) -> Option<String> {
        // Whichever of the two answered: a pattern typed with a person's answer belongs to the
        // person, and a model that minted one reported its own.
        self.human
            .last_pattern()
            .or_else(|| self.inner.last_pattern())
    }

    fn last_pattern_bounded(&self) -> bool {
        if self.human.last_pattern().is_some() {
            self.human.last_pattern_bounded()
        } else {
            self.inner.last_pattern_bounded()
        }
    }

    fn last_brief(&self) -> Option<String> {
        self.human.last_brief().or_else(|| self.inner.last_brief())
    }

    /// The model's bytes, not the person's: the corpus column is the input an ORACLE was given
    /// and the human's half has no such bytes. Where both answered, the model's is the exchange
    /// a reader came to check.
    fn last_reply(&self) -> Option<String> {
        self.inner.last_reply().or_else(|| self.human.last_reply())
    }

    fn last_advice(&self) -> Option<ModelAdvice> {
        // The model's verdict travels to the corpus row even when it lost the
        // decision to the timeout - that row is the disagreement signal.
        self.inner.last_advice()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod escalate_tests;

#[cfg(test)]
mod tell_tests {
    use super::*;

    /// The operator's words reach the model: a refusal with a reason and one without are
    /// different sentences.
    #[test]
    fn a_told_denial_carries_the_reason_and_an_untold_one_says_it_has_none() {
        let r = tests::request();
        let told = settle(
            &r,
            &Reply::Permission {
                option_id: "deny_and_tell".into(),
                pattern: None,
                note: Some("  use the scratch dir, not /tmp  ".into()),
                bounded: false,
            },
            "deadtrickster",
            10,
        );
        // Quoted and attributed: a sentence the model reads as the harness's own reasoning is
        // one it will argue with; one it reads as the operator's is an instruction. Trimmed
        // because the words were typed at a prompt.
        assert!(
            told.basis.contains("\"use the scratch dir, not /tmp\""),
            "{}",
            told.basis
        );
        assert!(told.basis.contains("deadtrickster"), "{}", told.basis);

        // Nothing typed is a denial with no reason, and says so rather than implying one was
        // given - and names how to give one.
        for empty in [None, Some("   ".to_string())] {
            let untold = settle(
                &r,
                &Reply::Permission {
                    option_id: "deny_and_tell".into(),
                    pattern: None,
                    note: empty,
                    bounded: false,
                },
                "deadtrickster",
                10,
            );
            assert!(
                untold.basis.contains("without saying why"),
                "{}",
                untold.basis
            );
            assert!(
                untold.basis.contains("deny_and_tell <why>"),
                "{}",
                untold.basis
            );
        }

        // Every other option is unchanged: this is about the one that asked.
        let plain = settle(
            &r,
            &Reply::Permission {
                option_id: "allow_once".into(),
                pattern: None,
                note: None,
                bounded: false,
            },
            "deadtrickster",
            10,
        );
        assert_eq!(plain.basis, "deadtrickster chose `allow_once` at the head");
    }
}
