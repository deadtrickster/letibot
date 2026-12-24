//! A Claude Code seat's operator question on a board nobody watches. The head's own board read
//! (`ServerFrame::Todos`) carries a seat's rows, but a question with no card is a question a
//! person hears about only when they open the pane; so each open one is relayed onto the main
//! session of a daemon whose first session is the operator's own - never a seat's child's, where
//! the seat is a head (`Sessions::relay_seat_asks`) - and the answer settles the seat's row where
//! it was asked.
//!
//! The shape is `crate::queue_asks`'s, because it is the same problem one door over: a board
//! whose owner has no head of its own.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::event::{Decider, DecisionOutcome, OnTimeout, SubagentAsk, todo_title};
use letibot_sessionlog::hub::{AnswerSink, CommandKind, Hub, Reply};
use letibot_sessionlog::question::QuestionAnswer;
use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::{Store, operator_asks};
use letibot_tools::builtins::todo::TodoBoard;

use crate::config::StoreAt;

/// How long an answered card is not posted again, while the seat's stored board catches up.
const ANSWERED_GRACE: Duration = Duration::from_secs(90);

/// How often a daemon looks while a seat is waiting on the person - the relay's own clock, since
/// nothing else in the pass is armed by a board that lives in another process.
pub const TICK: Duration = Duration::from_secs(15);

const PREFIX: &str = "seat-ask:";

/// One open question on a seat's board - or on the board of another session of this daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// The seat's id, which is what its board is keyed by (`cc@proj`, `lab2x1/cc-…`), or the
    /// session's id when `session` is set.
    pub seat: String,
    pub row: String,
    pub question: String,
    pub options: Vec<String>,
    /// The asker is a session of this daemon and not a Claude Code seat: its board is the
    /// session's own (`Store::todos`), and a live session takes the answer through its hub.
    pub session: bool,
}

impl Ask {
    /// Stable across passes and restarts, so one question is one card.
    pub fn req_id(&self) -> String {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self
            .seat
            .bytes()
            .chain([0])
            .chain(self.row.bytes())
            .chain([0])
            .chain(self.question.bytes())
        {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        format!("{PREFIX}{}:{h:016x}", self.seat)
    }
}

/// Every open operator ask on every seat's board the store holds. A seat with no board, and a
/// seat whose board cannot be read, contribute nothing: an absence is not an ending.
pub fn open_asks(store: &Store) -> Vec<Ask> {
    let mut out = Vec::new();
    for (seat, todos) in store.seat_boards().unwrap_or_default() {
        for (row, question, options) in operator_asks(&todos) {
            out.push(Ask {
                seat: seat.clone(),
                row: row.content.trim().to_string(),
                question: question.to_string(),
                options: options.to_vec(),
                session: false,
            });
        }
    }
    out
}

/// Every open operator ask on the boards of this daemon's OTHER top-level sessions (US-47). The
/// main session's own asks are its head's already, the queue's tree is [`crate::queue_asks`']
/// (named by role), and a child's reach its parent's head; the rest are sessions the operator
/// opened beside the one they sit in. On 2026-12-24 `/new asker` wrote a row waiting on the
/// operator and the head back on session 1 showed nothing: no line, alt-h nothing, `/asks` "nothing
/// is waiting on you" - only ctrl-s said `1 waiting`. A session is this daemon's when its row is in
/// the main session's project file, or when the daemon holds it open; `open` names those.
pub fn open_session_asks(
    store: &Store,
    main: &str,
    gatekeeper: &str,
    open: &dyn Fn(&str) -> bool,
) -> Vec<Ask> {
    let waiting = store.sessions_waiting_on_operator().unwrap_or_default();
    if waiting.is_empty() {
        return Vec::new();
    }
    let project = store.session_project(main).ok().flatten();
    let mut out = Vec::new();
    for id in waiting.keys() {
        if id == main || crate::queue_asks::in_queue_tree(gatekeeper, id) {
            continue;
        }
        let Some(row) = store.session(id).ok().flatten() else {
            continue;
        };
        if row.parent_session_id.is_some() {
            continue;
        }
        let mine = open(id)
            || project
                .as_ref()
                .is_some_and(|p| store.session_project(id).ok().flatten().as_ref() == Some(p));
        if !mine {
            continue;
        }
        for (item, question, options) in operator_asks(&store.todos(id).unwrap_or_default()) {
            out.push(Ask {
                seat: id.clone(),
                row: item.content.trim().to_string(),
                question: question.to_string(),
                options: options.to_vec(),
                session: true,
            });
        }
    }
    out
}

/// The card a head draws: a question, its choices the row's options, naming the seat that asked.
pub fn card(ask: &Ask, root: &str) -> SessionEvent {
    SessionEvent::DecisionRequested {
        req_id: ask.req_id(),
        subagent: Some(SubagentAsk {
            handle: ask.seat.clone(),
            task: todo_title(&ask.row).chars().take(100).collect(),
            root: root.to_string(),
            ..Default::default()
        }),
        kind: "question".into(),
        call_id: None,
        access: String::new(),
        summary: ask.question.clone(),
        target: String::new(),
        write_targets: Vec::new(),
        edits: Vec::new(),
        detail: format!("its board row: {}", ask.row),
        options: Vec::new(),
        options_note: String::new(),
        choices: ask.options.clone(),
        because: if ask.session {
            format!(
                "another session of this daemon, `{}`, asks you on its board; you are in another \
                 session, so the ask is here and the answer goes to its row",
                ask.seat
            )
        } else {
            format!(
                "the Claude Code seat `{}` asks you on its board; a seat has no head of its own, so \
                 the ask is here and the answer goes to its row",
                ask.seat
            )
        },
        advice: None,
        shadow: None,
        deadline: None,
        on_timeout: OnTimeout::Ask,
    }
}

/// Cards answered recently, by `req_id`, so a pass does not post one again before the row moves.
pub type Answered = Arc<Mutex<HashMap<String, Instant>>>;

/// Bring the daemon's pending set in line with `asks`, shown on `root`: post the new ones and
/// withdraw the settled ones. Returns how many were posted.
pub fn relay(
    root: &Arc<Hub>,
    registry: &Arc<Registry>,
    at: Option<StoreAt>,
    asks: &[Ask],
    answered: &Answered,
) -> usize {
    let set = registry.pending_asks();
    set.set_main(root);
    let open: Vec<String> = set
        .ids()
        .into_iter()
        .filter(|id| id.starts_with(PREFIX))
        .collect();
    let want: HashMap<String, &Ask> = asks.iter().map(|a| (a.req_id(), a)).collect();
    for id in open.iter().filter(|id| !want.contains_key(*id)) {
        set.withdraw(id, "the seat's row no longer asks you anything");
    }
    let now = Instant::now();
    let mut recent = answered.lock().unwrap_or_else(|e| e.into_inner());
    recent.retain(|_, at| now.duration_since(*at) < ANSWERED_GRACE);
    let mut posted = 0;
    for (id, ask) in &want {
        if open.contains(id) || recent.contains_key(id) {
            continue;
        }
        let sink = Arc::new(Relay {
            ask: (*ask).clone(),
            registry: registry.clone(),
            root: Arc::downgrade(root),
            at: at.clone(),
            answered: answered.clone(),
        });
        if set.post(card(ask, &root.session_id()), sink) {
            // Said on the main session's log as well as drawn: a head that attaches later reads
            // the card, and the person reading now sees the line arrive.
            root.warn(
                "waiting_on_operator",
                format!(
                    "`{}` asks: {} (on its row `{}`) - the card is on this session",
                    ask.seat,
                    ask.question,
                    todo_title(&ask.row)
                ),
            );
            posted += 1;
        }
    }
    posted
}

/// Where one relayed card's answer goes: the asking seat's row, in the store the bridge reads.
/// The seat itself is another process, so the row is settled here and the bridge adopts it on its
/// next pass - which is what wakes the session. A sibling SESSION of this daemon (US-47) is open
/// here: its hub takes the answer as the row's own `AnswerTodo`, the same door its own head uses,
/// so its model is told at once; one that is not open has its stored board settled and reads the
/// answer when it next opens - `queue_asks`'s rule.
struct Relay {
    ask: Ask,
    registry: Arc<Registry>,
    root: Weak<Hub>,
    at: Option<StoreAt>,
    answered: Answered,
}

impl Relay {
    fn settle_stored(&self, answer: &QuestionAnswer) -> Result<String, String> {
        let at = self.at.as_ref().ok_or("no store")?;
        let store = at.open().map_err(|e| e.to_string())?;
        let rows = if self.ask.session {
            store.todos(&self.ask.seat)
        } else {
            store.seat_todos(&self.ask.seat)
        }
        .map_err(|e| e.to_string())?;
        let board = TodoBoard::new(rows);
        crate::operator_ask::settle(&board, &self.ask.row, &self.ask.question, answer)?;
        let settled = board.snapshot();
        let written = if self.ask.session {
            store.put_todos(&self.ask.seat, &settled)
        } else {
            store.put_seat_todos(&self.ask.seat, &settled)
        };
        written.map_err(|e| e.to_string())?;
        Ok(format!("written on `{}`'s board", self.ask.seat))
    }

    /// The answer, to a live sibling session's hub when there is one, else to its stored board.
    fn settle(
        &self,
        req_id: &str,
        identity: &str,
        answer: &QuestionAnswer,
    ) -> Result<String, String> {
        if self.ask.session
            && let Some(hub) = self.registry.get(&self.ask.seat)
            && hub.submit_daemon(
                identity,
                req_id,
                CommandKind::AnswerTodo {
                    content: self.ask.row.clone(),
                    question: self.ask.question.clone(),
                    answer: answer.clone(),
                },
            )
        {
            return Ok(format!("sent to `{}`", self.ask.seat));
        }
        self.settle_stored(answer)
    }
}

impl AnswerSink for Relay {
    fn answer(&self, req_id: &str, identity: &str, reply: &Reply) -> bool {
        let Reply::Question(answer) = reply else {
            return false;
        };
        let said = self.settle(req_id, identity, answer);
        self.answered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req_id.to_string(), Instant::now());
        let basis = match &said {
            Ok(s) => s.clone(),
            Err(why) => format!("the answer was not taken: {why}"),
        };
        if let Some(root) = self.root.upgrade() {
            root.publish(SessionEvent::DecisionAnswered {
                req_id: req_id.to_string(),
                outcome: DecisionOutcome::Cancelled,
                by: Decider {
                    kind: "human".into(),
                    identity: identity.to_string(),
                },
                basis,
                late: false,
            });
        }
        said.is_ok()
    }

    /// An interrupt of the main session's turn is not an answer to a seat's row.
    fn cancel(&self, _why: &str) {}

    fn describe(&self) -> String {
        format!("the operator, for `{}`'s board", self.ask.seat)
    }
}

#[cfg(test)]
mod tests;
