//! Which of the box's server queues this session's model calls join: llama-server's
//! `X-Llama-Priority` - `interactive` while a person is waiting on the answer, `batch` otherwise.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use letibot_provider::priority::{Priority, Waiting};
use letibot_sessionlog::hub::Hub;

/// Nobody has said a person is waiting: the head count decides.
const NOBODY: u8 = 0;
/// The row that opened this turn is a person's own words.
const A_PERSON: u8 = 1;
/// A side call is running inside the turn: a summary is nobody's wait, whoever is watching.
const A_SIDE_CALL: u8 = 2;

/// This session's own state, as its provider reads it at every request: the head count is the
/// hub's live fact, and the two flags are the turn's.
#[derive(Clone)]
pub(crate) struct PersonWaiting {
    hub: Arc<Hub>,
    state: Arc<AtomicU8>,
}

impl PersonWaiting {
    pub(crate) fn new(hub: Arc<Hub>) -> Self {
        PersonWaiting {
            hub,
            state: Arc::new(AtomicU8::new(NOBODY)),
        }
    }

    /// The reading a door takes: both halves are live, so a head that attached a moment ago counts
    /// and so does a line typed since the turn began. Only a head that means somebody is waiting
    /// counts: the bridge holds a `remote` head on every package, and that is a program watching.
    pub(crate) fn reading(&self) -> Waiting {
        let hub = self.hub.clone();
        let state = self.state.clone();
        Waiting::new(move || {
            read(
                hub.heads_where(a_waiting_head),
                state.load(Ordering::Relaxed),
            )
        })
    }

    /// A turn began: nobody has spoken yet, and whoever is watching is the hub's to say.
    pub(crate) fn a_turn_begins(&self) {
        self.state.store(NOBODY, Ordering::Relaxed);
    }

    /// The line that opened this turn is a person's own typing. Read by the balance rule (R509): a
    /// door this daemon has been told cannot pay is not sent a turn UNBIDDEN, and a person's own
    /// prompt is the one call that can prove a top-up - it is their act, not the daemon's.
    pub(crate) fn a_person_opened_this_turn(&self) -> bool {
        self.state.load(Ordering::Relaxed) == A_PERSON
    }

    /// The line that opened this turn is a person's own typing - at one of their heads, or on
    /// their own command line - so somebody is waiting on the answer even with no head attached to
    /// this session. A seat's line never comes here: see [`a_persons_head`].
    pub(crate) fn a_person_spoke(&self) {
        self.state.store(A_PERSON, Ordering::Relaxed);
    }

    /// A side call is about to run: from here until the guard drops, no request claims
    /// `interactive`.
    pub(crate) fn a_side_call(&self) -> SideCall {
        SideCall {
            state: self.state.clone(),
            was: self.state.swap(A_SIDE_CALL, Ordering::Relaxed),
        }
    }
}

/// The state a side call borrowed; dropped after it, the turn's own claim is in force again.
pub(crate) struct SideCall {
    state: Arc<AtomicU8>,
    was: u8,
}

impl Drop for SideCall {
    fn drop(&mut self) {
        self.state.store(self.was, Ordering::Relaxed);
    }
}

/// The class one request claims, from the facts the daemon holds: a head attached, or a person's
/// own line opening the turn, is somebody waiting - and a side call inside that turn is not.
fn read(heads: usize, state: u8) -> Priority {
    match state {
        A_SIDE_CALL => Priority::Batch,
        A_PERSON => Priority::Interactive,
        _ if heads > 0 => Priority::Interactive,
        _ => Priority::Batch,
    }
}

/// The head kinds a person types at: rano's terminal, and an editor's ACP client (Zed and the
/// like), which is a person typing in an editor. Every other kind is a program's - the bridge's
/// `remote` seat and the TUI's own one-shot commands, `flowy` - and a program's line is not a
/// person waiting, whoever hands it the keyboard.
///
/// The LIST lives in `letibot_sessionlog::stop::a_persons_head`, because the door that decides a
/// stop's cause reads it too (R535): one list, so what a person's head is cannot be one thing here
/// and another where a stop is recorded.
pub(crate) fn a_persons_head(kind: &str) -> bool {
    letibot_sessionlog::stop::a_persons_head(kind)
}

/// Whether a head of this kind means somebody is WAITING on this answer - the queue priority's
/// question, one wider than [`a_persons_head`]'s: a chat is a person reading a reply and still
/// nobody's hand on a stop. A bridge's `remote` head is a seat's program and waits for nobody.
pub(crate) fn a_waiting_head(kind: &str) -> bool {
    a_persons_head(kind) || kind.trim() == letibot_sessionlog::peer::CHAT_HEAD_KIND
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A head is a person at a keyboard with the conversation drawn: whoever the turn was opened
    /// for, the answer is being waited for.
    #[test]
    fn a_session_with_a_head_attached_is_interactive() {
        assert_eq!(read(1, NOBODY), Priority::Interactive);
        assert_eq!(read(2, NOBODY), Priority::Interactive);
    }

    /// A child nobody is watching - a subagent, a queue session - is work for the fleet, and it
    /// must not take a seat an operator's turn is waiting on.
    #[test]
    fn a_headless_sessions_turn_is_batch() {
        assert_eq!(read(0, NOBODY), Priority::Batch);
    }

    /// A person typed the line at their terminal and then walked away from it: nobody's head is
    /// attached, and the answer is still theirs.
    #[test]
    fn a_persons_own_line_is_interactive_without_a_head() {
        assert_eq!(read(0, A_PERSON), Priority::Interactive);
    }

    /// A person's typing is a person's whether their head is a terminal or an editor's agent, and
    /// a bridged seat (`remote`) or `flowy` is a program's.
    #[test]
    fn a_persons_head_is_the_terminal_and_the_editors_agent() {
        assert!(a_persons_head("tui"));
        assert!(a_persons_head(" tui "));
        assert!(a_persons_head("acp"));
        assert!(!a_persons_head("remote"));
        assert!(!a_persons_head("flowy"));
        assert!(!a_persons_head(""));
    }

    /// A compaction summary or a fold runs inside a turn somebody is watching, and it is not what
    /// they are waiting for: `batch` wins over both other facts.
    #[test]
    fn a_side_call_inside_an_attended_turn_is_batch() {
        assert_eq!(read(1, A_SIDE_CALL), Priority::Batch);
        assert_eq!(read(0, A_PERSON | A_SIDE_CALL), Priority::Batch);
    }

    /// The guard gives the turn's own claim back, so the rounds after a summary are interactive
    /// again - and a side call nested in a side call does not leave `batch` behind.
    #[test]
    fn a_side_call_gives_the_turn_its_claim_back() {
        let state = Arc::new(AtomicU8::new(A_PERSON));
        let waiting = PersonWaiting {
            hub: Hub::new("s-priority"),
            state: state.clone(),
        };
        {
            let _side = waiting.a_side_call();
            assert_eq!(state.load(Ordering::Relaxed), A_SIDE_CALL);
        }
        assert_eq!(state.load(Ordering::Relaxed), A_PERSON);
        waiting.a_turn_begins();
        assert_eq!(state.load(Ordering::Relaxed), NOBODY);
    }

    /// A seat's head is a program watching, not a person waiting; a person's head is.
    #[test]
    fn a_bridges_head_does_not_wait_and_a_persons_head_does() {
        use letibot_sessionlog::protocol::Caps;
        let waiting = PersonWaiting::new(Hub::new("s-heads"));
        assert_eq!(waiting.reading().read(), Priority::Batch);
        let _bridge = waiting.hub.attach("remote", "cc@seat", Caps::default(), 0);
        assert_eq!(waiting.reading().read(), Priority::Batch);
        let _tui = waiting.hub.attach("tui", "dead@lab2x1", Caps::default(), 0);
        assert_eq!(waiting.reading().read(), Priority::Interactive);
        let other = PersonWaiting::new(Hub::new("s-heads-acp"));
        let _acp = other.hub.attach("acp", "zed", Caps::default(), 0);
        assert_eq!(other.reading().read(), Priority::Interactive);
    }

    /// The head API holds a `chat` head for a whole completion, so a chat turn is waited on and
    /// must not queue behind a batch. The head count carries it: a chat line is still nobody's hand,
    /// so `a_person_spoke` never fires for one.
    #[test]
    fn a_chat_head_waits_for_the_answer() {
        use letibot_sessionlog::peer::CHAT_HEAD_KIND;
        use letibot_sessionlog::protocol::Caps;
        let waiting = PersonWaiting::new(Hub::new("s-chat"));
        assert_eq!(waiting.reading().read(), Priority::Batch);
        let _chat = waiting
            .hub
            .attach(CHAT_HEAD_KIND, "librechat:work", Caps::default(), 0);
        assert_eq!(
            waiting.reading().read(),
            Priority::Interactive,
            "a person reading an answer in a chat window is waiting on it"
        );
        // The two lists are not the same list, and this is the only place that widens it.
        assert!(a_waiting_head(CHAT_HEAD_KIND));
        assert!(
            !a_persons_head(CHAT_HEAD_KIND),
            "a chat head is not a person's keyboard: the stop list is untouched"
        );
        assert!(
            !a_waiting_head("remote"),
            "a seat's head still waits for nobody"
        );
    }
}
